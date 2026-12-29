//! Mac: which screen effects each program carries, kept beside the shader
//! cache. `VICTORY_POSTFX_*` ask it of every program the title shows
//! (`victory_shader::emit::strips_in`, 2.7 ms each, mostly the decoding), also
//! where the translation itself then comes from the cache; the second run and
//! those after it read the answers here, all at once, instead.
//!
//! One file of records in the cache's folder, which is of one translator: with
//! another the answers are asked anew. A record is the program's hash, the
//! effects asked for, those found, and a check of the three; what does not
//! check (a run stopped as it wrote, or two that wrote at once) ends what is
//! read, and those programs are asked again.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use victory_shader::emit::Strips;

const NAME: &str = "effects.kept";
/// The hash, asked, found, the check.
const RECORD: usize = 32 + 1 + 1 + 4;

fn bits(s: Strips) -> u8 {
    [s.vignette, s.gradient, s.dof, s.heat_haze].iter().enumerate().map(|(n, &on)| u8::from(on) << n).sum()
}

fn strips(bits: u8) -> Strips {
    let on = |n: u8| bits >> n & 1 != 0;
    Strips { vignette: on(0), gradient: on(1), dof: on(2), heat_haze: on(3) }
}

fn record(hash: &[u8; 32], asked: u8, found: u8) -> [u8; RECORD] {
    let mut r = [0; RECORD];
    r[..32].copy_from_slice(hash);
    r[32] = asked;
    r[33] = found;
    let check = blake3::hash(&r[..34]);
    r[34..].copy_from_slice(&check.as_bytes()[..4]);
    r
}

/// The answers known, and the file that takes the new ones.
#[derive(Default)]
pub(crate) struct Kept {
    found: HashMap<([u8; 32], u8), u8>,
    file: Option<File>,
}

impl Kept {
    /// Those kept in `folder`; without its file, or where it cannot be
    /// written, only this run's.
    pub(crate) fn open(folder: &Path) -> Kept {
        let path = folder.join(NAME);
        let mut found = HashMap::new();
        // Bound a damaged file, and repair only a short or invalid tail in
        // the very file we read. A read error leaves the file unchanged.
        const MAX_RECORDS: usize = 262_144;
        // An append-only handle cannot truncate a damaged suffix on all
        // Windows hosts. Open the read/repair handle separately, then use
        // append mode for each subsequent record.
        let file = std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&path).and_then(|f| {
            let initial = f.metadata()?.len();
            let mut r = [0; RECORD];
            let mut good = 0;
            let mut input = std::io::BufReader::new(&f);
            for _ in 0..MAX_RECORDS {
                if let Err(e) = input.read_exact(&mut r) {
                    if e.kind() == std::io::ErrorKind::UnexpectedEof {
                        break;
                    }
                    return Err(e);
                }
                let hash: [u8; 32] = r[..32].try_into().expect("32 bytes");
                if r[32] > 15 || r[33] & !r[32] != 0 || r != record(&hash, r[32], r[33]) {
                    break;
                }
                found.insert((hash, r[32]), r[33]);
                good += RECORD;
            }
            drop(input);
            // Do not discard a new record appended by another translator
            // while this one was reading the journal.
            if initial != good as u64 && f.metadata()?.len() == initial {
                f.set_len(good as u64)?;
            }
            drop(f);
            std::fs::OpenOptions::new().append(true).open(&path)
        });
        if let Err(e) = &file {
            tracing::warn!(error = %e, path = %path.display(), "the programs' screen effects are not kept, and asked anew every run");
        }
        Kept { found, file: file.ok() }
    }

    pub(crate) fn len(&self) -> usize {
        self.found.len()
    }

    pub(crate) fn get(&self, hash: &[u8; 32], asked: Strips) -> Option<Strips> {
        self.found.get(&(*hash, bits(asked))).map(|&f| strips(f))
    }

    pub(crate) fn keep(&mut self, hash: &[u8; 32], asked: Strips, found: Strips) {
        let (asked, found) = (bits(asked), bits(found));
        if self.found.insert((*hash, asked), found).is_none()
            && let Some(file) = &mut self.file
            && file.write_all(&record(hash, asked, found)).is_err()
        {
            self.file = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOF: Strips = Strips { vignette: false, gradient: false, dof: true, heat_haze: false };
    const BOTH: Strips = Strips { vignette: true, gradient: false, dof: true, heat_haze: false };

    /// The next run has the answers of the one before, each for the effects it
    /// was asked with.
    #[test]
    fn the_next_run_reads_the_answers() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = Kept::open(dir.path());
        first.keep(&[1; 32], BOTH, DOF);
        first.keep(&[2; 32], BOTH, Strips::default());
        first.keep(&[1; 32], BOTH, DOF);
        drop(first);
        let next = Kept::open(dir.path());
        assert_eq!(next.len(), 2);
        assert_eq!(next.get(&[1; 32], BOTH), Some(DOF));
        assert_eq!(next.get(&[2; 32], BOTH), Some(Strips::default()));
        assert_eq!(next.get(&[1; 32], DOF), None, "asked otherwise");
        assert_eq!(next.get(&[3; 32], BOTH), None);
    }

    /// A valid checksum cannot make an impossible answer usable. Another
    /// set of effects may have been requested in an older build.
    #[test]
    fn rejects_effects_that_were_not_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NAME);
        std::fs::write(&path, record(&[4; 32], bits(DOF), bits(BOTH))).unwrap();
        let mut kept = Kept::open(dir.path());
        assert_eq!(kept.get(&[4; 32], DOF), None);
        kept.keep(&[4; 32], DOF, DOF);
        drop(kept);
        assert_eq!(std::fs::read(&path).unwrap(), record(&[4; 32], bits(DOF), bits(DOF)));
    }

    /// A record cut short or changed is not believed, and those written after
    /// it is found are read again.
    #[test]
    fn a_broken_record_is_asked_again() {
        for cut in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut first = Kept::open(dir.path());
            first.keep(&[1; 32], BOTH, DOF);
            first.keep(&[2; 32], BOTH, DOF);
            drop(first);
            let path = dir.path().join(NAME);
            let mut bytes = std::fs::read(&path).unwrap();
            if cut {
                bytes.truncate(RECORD + 20);
            } else {
                bytes[RECORD + 33] ^= 1;
            }
            std::fs::write(&path, &bytes).unwrap();
            let mut next = Kept::open(dir.path());
            assert_eq!((next.get(&[1; 32], BOTH), next.get(&[2; 32], BOTH)), (Some(DOF), None));
            next.keep(&[2; 32], BOTH, BOTH);
            drop(next);
            let last = Kept::open(dir.path());
            assert_eq!((last.get(&[1; 32], BOTH), last.get(&[2; 32], BOTH)), (Some(DOF), Some(BOTH)));
        }
    }
}
