//! macOS port: the title's films, as it opens them.
//!
//! The title plays its films with the Bink DLL it ships. This stands between
//! the two at one place, `BinkOpenWithOptions`, by giving the executable's
//! import of it an address of ours; every other call goes straight to the DLL.
//!
//! `VICTORY_SKIP_INTRO=1` ends the studio's film before the loading screen
//! with its first frame. The title waits for that film to end, about 15
//! seconds, and no button cuts it short. How long a film is it takes from
//! the handle the DLL returns: for this one film the handle says one frame.
//! The title then shows that frame, finds the film at its end and goes on by
//! its own steps, as it does after the whole of it. The film is told from
//! every other (the televisions of the world, the pictures of the menus) by
//! the numbers at the start of its data; no name or picture of it is here
//! (docs/asset-policy.md), and another film of another build plays whole.
//!
//! `VICTORY_MOVIE_LOG=1` writes each opened film into the log (its name if it
//! has one, size, length and flags) and changes nothing.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use victory_pe::ImportSymbol;

use crate::{ImportResolver, Provenance, Resolution};

/// The switch that ends the studio's film at its first frame.
pub const SKIP: &str = "VICTORY_SKIP_INTRO";
/// The switch of the log.
pub const LOG: &str = "VICTORY_MOVIE_LOG";

/// What is asked for, read once.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Asked {
    skip: bool,
    log: bool,
}

fn asked() -> Asked {
    static ASKED: OnceLock<Asked> = OnceLock::new();
    let on = |name| std::env::var(name).is_ok_and(|v| v.trim() == "1");
    *ASKED.get_or_init(|| Asked { skip: on(SKIP), log: on(LOG) })
}

/// Whether anything here is asked for.
pub fn wanted() -> bool {
    asked() != Asked::default()
}

/// The DLL and the function that opens a film.
const DLL: &str = "bink2scarlett.dll";
const OPEN: &str = "BinkOpenWithOptions";

/// Of its flags: the first argument is the film's data, not its name.
const FROM_MEMORY: u32 = 0x0400_0000;

/// The DLL's own function, once an import of it was answered with [`open`].
static REAL: AtomicUsize = AtomicUsize::new(0);

/// What the start of a film's handle says (RAD's `BINK`): the size of the
/// picture, how many frames there are, the one it is at and the one last
/// decoded, and the frame rate as a fraction.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Film {
    width: u32,
    height: u32,
    frames: u32,
    frame: u32,
    last: u32,
    rate: u32,
    per: u32,
}

/// The start of a film's data: its kind (`KB2` and a letter), its size less
/// these two words, how many frames it has, the bytes of the largest, the
/// frames again, and the size of the picture.
type Start = [u32; 7];

/// Whether these are the numbers of the studio's film before the loading
/// screen: 450 frames of 3840x2160 (15 seconds), the largest of 678,124 bytes.
fn is_intro(start: &Start) -> bool {
    start[0] & 0xff_ffff == u32::from_le_bytes(*b"KB2\0")
        && start[2..] == [450, 678_124, 450, 3840, 2160]
}

type Open = extern "system" fn(name: *const u64, options: *const u8, flags: u32) -> *mut Film;

/// An [`ImportResolver`] in front of `inner` for the executable's imports.
pub struct Movies<'a> {
    inner: &'a dyn ImportResolver,
    on: bool,
}

impl<'a> Movies<'a> {
    /// `on`: whether anything asks for it ([`wanted`]); if not, `inner`
    /// answers alone.
    pub fn new(inner: &'a dyn ImportResolver, on: bool) -> Self {
        Movies { inner, on }
    }
}

impl ImportResolver for Movies<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let found = self.inner.resolve(dll, symbol);
        if self.on
            && dll.eq_ignore_ascii_case(DLL)
            && matches!(symbol, ImportSymbol::Name { name, .. } if name == OPEN)
            // (Only the DLL the title ships: a stub of ours opens nothing.)
            && let Resolution::Found { address, provenance: Provenance::Title } = found
        {
            REAL.store(address, Ordering::Release);
            return Resolution::Found { address: open as *const () as usize, provenance: Provenance::Title };
        }
        found
    }
}

/// `N` bytes of our own memory at `at`, or nothing if they are not mapped.
#[cfg(windows)]
fn bytes<const N: usize>(at: u64) -> Option<[u8; N]> {
    use windows_sys::Win32::System::{Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess};
    let mut out = [0u8; N];
    // SAFETY: the system copies into `out` and reports an address it cannot read.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), at as *const _, out.as_mut_ptr().cast(), N, std::ptr::null_mut())
    };
    (at >= 0x1_0000 && ok != 0).then_some(out)
}

#[cfg(not(windows))]
fn bytes<const N: usize>(_: u64) -> Option<[u8; N]> {
    None
}

/// The first words of the film's data at `at`.
fn start(at: u64) -> Option<Start> {
    let bytes = bytes::<28>(at)?;
    Some(std::array::from_fn(|n| u32::from_le_bytes(bytes[n * 4..][..4].try_into().unwrap())))
}

/// The text at `at`, if it is one of up to 127 letters.
fn text(at: u64) -> Option<String> {
    let bytes = bytes::<128>(at)?;
    let text = std::str::from_utf8(&bytes[..bytes.iter().position(|&b| b == 0)?]).ok()?;
    (!text.is_empty() && text.chars().all(|c| c.is_ascii_graphic() || c == ' ')).then(|| text.to_owned())
}

/// Opens a film for the title, with the DLL's own function.
extern "system" fn open(name: *const u64, options: *const u8, flags: u32) -> *mut Film {
    // SAFETY: stored by `resolve` before any title code ran; the DLL's function.
    let real: Open = unsafe { std::mem::transmute(REAL.load(Ordering::Acquire)) };
    opened(asked(), real(name, options, flags), name, flags)
}

/// What the title gets for the handle `film` the DLL returned.
fn opened(asked: Asked, film: *mut Film, name: *const u64, flags: u32) -> *mut Film {
    let start = if flags & FROM_MEMORY != 0 { start(name as u64) } else { None };
    // SAFETY: a handle the DLL just returned starts with these fields, and
    // nobody else has it yet.
    let Some(is) = (unsafe { film.as_mut() }) else {
        if asked.log {
            tracing::info!(flags = %format_args!("{flags:#x}"), path = said(name, flags), "film not opened");
        }
        return film;
    };
    let intro = start.is_some_and(|s| is_intro(&s));
    if asked.log {
        tracing::info!(flags = %format_args!("{flags:#x}"), path = said(name, flags), ?start, intro, ?is, "film opened");
    }
    // (One that says another length than its data is not the film we know.)
    if asked.skip && intro && is.frames == 450 {
        is.frames = 1;
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!("the studio's film before the loading screen ends with its first frame ({SKIP}=1)"));
    }
    film
}

/// The path in the title's description of a film it opens by name: a
/// pointer to the file system's prefix, a number, a pointer to the path.
fn said(name: *const u64, flags: u32) -> Option<String> {
    if flags & FROM_MEMORY != 0 {
        return None;
    }
    let words = bytes::<24>(name as u64)?;
    text(u64::from_le_bytes(words[16..].try_into().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIND: u32 = u32::from_le_bytes(*b"KB2n");
    const INTRO: Start = [KIND, 0x0123_4567, 450, 678_124, 450, 3840, 2160];

    fn film(start: &Start) -> Film {
        Film { width: start[5], height: start[6], frames: start[2], frame: 1, last: u32::MAX, rate: 30, per: 1 }
    }

    /// Every number has to fit: the televisions' films are as long or as
    /// large, never both.
    #[test]
    fn only_the_studios_film_is_the_intro() {
        assert!(is_intro(&INTRO));
        assert!(is_intro(&[u32::from_le_bytes(*b"KB2j"), 1, 450, 678_124, 450, 3840, 2160]), "size and revision tell nothing");
        for n in [0, 2, 3, 4, 5, 6] {
            let mut other = INTRO;
            other[n] ^= 1;
            assert!(!is_intro(&other), "word {n}");
        }
        assert!(!is_intro(&[KIND, 9, 150, 0xaa, 150, 512, 512]));
        assert!(!is_intro(&[0; 7]));
    }

    struct Dll(Provenance);
    impl ImportResolver for Dll {
        fn resolve(&self, _: &str, symbol: &ImportSymbol) -> Resolution {
            match symbol {
                ImportSymbol::Name { name, .. } if name == "nobody has it" => Resolution::Missing,
                _ => Resolution::Found { address: 0x1234, provenance: self.0 },
            }
        }
    }

    /// One import of one DLL is ours, and only when asked and when the DLL is
    /// the title's own.
    #[test]
    fn only_the_opening_of_films_goes_through_us() {
        let name = |name: &str| ImportSymbol::Name { hint: 0, name: name.into() };
        let theirs = |provenance| Resolution::Found { address: 0x1234, provenance };
        let ours = Resolution::Found { address: open as *const () as usize, provenance: Provenance::Title };
        let (title, host) = (Dll(Provenance::Title), Dll(Provenance::Host));
        let on = Movies::new(&title, true);
        assert_eq!(on.resolve("Bink2Scarlett.dll", &name(OPEN)), ours);
        assert_eq!(on.resolve("BINK2SCARLETT.DLL", &name(OPEN)), ours);
        assert_eq!(on.resolve("Bink2Scarlett.dll", &name("BinkClose")), theirs(Provenance::Title));
        assert_eq!(on.resolve("Bink2Scarlett.dll", &ImportSymbol::Ordinal(3)), theirs(Provenance::Title));
        assert_eq!(on.resolve("other.dll", &name(OPEN)), theirs(Provenance::Title));
        assert_eq!(on.resolve("other.dll", &name("nobody has it")), Resolution::Missing);
        assert_eq!(Movies::new(&title, false).resolve("Bink2Scarlett.dll", &name(OPEN)), theirs(Provenance::Title));
        assert_eq!(Movies::new(&host, true).resolve("Bink2Scarlett.dll", &name(OPEN)), theirs(Provenance::Host));
    }

    /// The handle the title gets: the same one, one frame long for the intro
    /// alone, and only when asked.
    #[cfg(windows)]
    #[test]
    fn the_intro_says_one_frame_and_every_other_film_its_own() {
        let (skip, log) = (Asked { skip: true, log: false }, Asked { skip: false, log: true });
        let other: Start = [KIND, 0x0123_4567, 450, 678_124, 450, 1920, 1080];
        let get = |asked, start: &Start, flags| {
            let mut film = film(start);
            let at = &raw mut film;
            assert_eq!(opened(asked, at, start.as_ptr().cast(), flags), at);
            film
        };
        let memory = FROM_MEMORY | 0x10_4448;
        assert_eq!(get(skip, &INTRO, memory), Film { frames: 1, ..film(&INTRO) });
        assert_eq!(get(skip, &other, memory), film(&other));
        assert_eq!(get(log, &INTRO, memory), film(&INTRO));
        assert_eq!(get(Asked::default(), &INTRO, memory), film(&INTRO));
        // Without the flag the argument is no data, whatever lies there.
        assert_eq!(get(skip, &INTRO, 0x10_4448), film(&INTRO));
        // A film that did not open stays one, and an address nobody has is not read.
        let none = std::ptr::null_mut();
        assert_eq!(opened(skip, none, INTRO.as_ptr().cast(), memory), none);
        assert_eq!(opened(log, none, 8 as *const u64, 0), none);
        let mut film = film(&INTRO);
        opened(skip, &mut film, 8 as *const u64, memory);
        assert_eq!(film.frames, 450);
    }
}
