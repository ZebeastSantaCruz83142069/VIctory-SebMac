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
use std::io::{Read, Seek, SeekFrom, Write};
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

/// Only shorten the journal if it is still the size we began reading.
/// A second translator may have finished or repaired a partial record.
fn repair_tail(file: &mut File, initial: u64, good: u64) -> std::io::Result<()> {
    if good < initial && file.seek(SeekFrom::End(0))? == initial {
        file.set_len(good)?;
    }
    Ok(())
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
        let file = std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&path).and_then(|mut f| {
            // Query the length by seeking. File metadata on a pipeline
            // worker can deadlock under Wine and Rosetta (see read_file).
            let initial = f.seek(SeekFrom::End(0))?;
            f.rewind()?;
            let mut r = [0; RECORD];
            let mut good = 0;
            let mut input = std::io::BufReader::new((&f).take(initial));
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
            repair_tail(&mut f, initial, good as u64)?;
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

    #[test]
    fn repair_leaves_a_concurrently_completed_or_shortened_journal_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NAME);
        let first = record(&[1; 32], bits(BOTH), bits(DOF));
        let second = record(&[2; 32], bits(BOTH), bits(BOTH));
        let mut writer = File::create(&path).unwrap();
        writer.write_all(&first).unwrap();
        writer.write_all(&second[..5]).unwrap();
        let mut reader = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let initial = reader.seek(SeekFrom::End(0)).unwrap();
        writer.write_all(&second[5..]).unwrap();
        repair_tail(&mut reader, initial, RECORD as u64).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), [first, second].concat());

        writer.set_len(0).unwrap();
        repair_tail(&mut reader, initial, RECORD as u64).unwrap();
        assert_eq!(reader.seek(SeekFrom::End(0)).unwrap(), 0);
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
