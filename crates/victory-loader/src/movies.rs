//! macOS port: the title's movies, as it opens them.
//!
//! The title plays its films with the Bink DLL it ships. This stands between
//! the two at one place, `BinkOpenWithOptions`, by giving the executable's
//! import of it an address of ours; every other call goes straight to the DLL.
//!
//! `VICTORY_MOVIE_LOG=1` writes each opened film into the log (its name,
//! size, length and flags) and changes nothing.

use std::sync::atomic::{AtomicUsize, Ordering};

use victory_pe::ImportSymbol;

use crate::{ImportResolver, Provenance, Resolution};

/// The switch of the log.
pub const LOG: &str = "VICTORY_MOVIE_LOG";

/// Whether [`LOG`] asks for the log.
pub fn wanted() -> bool {
    std::env::var(LOG).is_ok_and(|v| v.trim() == "1")
}

/// The DLL and the function that opens a film.
const DLL: &str = "bink2scarlett.dll";
const OPEN: &str = "BinkOpenWithOptions";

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

type Open = extern "system" fn(name: *const u64, options: *const u8, flags: u32) -> *mut Film;

/// An [`ImportResolver`] in front of `inner` for the executable's imports.
pub struct Movies<'a> {
    inner: &'a dyn ImportResolver,
    on: bool,
}

impl<'a> Movies<'a> {
    /// `on`: whether anything asks for it; if not, `inner` answers alone.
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
            && let Resolution::Found { address, provenance: Provenance::Title } = found
        {
            REAL.store(address, Ordering::Release);
            return Resolution::Found { address: open as *const () as usize, provenance: Provenance::Title };
        }
        found
    }
}

/// `len` bytes of our own memory at `at`, or nothing if it is not mapped.
#[cfg(windows)]
fn bytes(at: u64, len: usize) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::{Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess};
    let mut out = vec![0u8; len];
    // SAFETY: the system copies into `out` and reports an address it cannot read.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), at as *const _, out.as_mut_ptr().cast(), len, std::ptr::null_mut())
    };
    (at >= 0x1_0000 && ok != 0).then_some(out)
}

#[cfg(not(windows))]
fn bytes(_: u64, _: usize) -> Option<Vec<u8>> {
    None
}

/// The text at `at`, if it is one.
fn text(at: u64) -> Option<String> {
    // Less of it where the page after the text is not mapped.
    let bytes = [256, 64, 16].into_iter().find_map(|len| bytes(at, len))?;
    let end = bytes.iter().position(|&b| b == 0)?;
    let text = std::str::from_utf8(&bytes[..end]).ok()?;
    (!text.is_empty() && text.chars().all(|c| c.is_ascii_graphic() || c == ' ')).then(|| text.to_owned())
}

extern "system" fn open(name: *const u64, options: *const u8, flags: u32) -> *mut Film {
    // SAFETY: stored by `resolve` before any title code ran; the DLL's function.
    let real: Open = unsafe { std::mem::transmute(REAL.load(Ordering::Acquire)) };
    let film = real(name, options, flags);
    let words = bytes(name as u64, 32).unwrap_or_default();
    let word = |n: usize| words.get(n * 8..n * 8 + 8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()));
    // SAFETY: a handle the DLL just returned starts with these fields.
    let is = (!film.is_null()).then(|| unsafe { *film });
    tracing::info!(
        direct = text(name as u64),
        name = text(word(0)),
        second = %format_args!("{:#x}", word(1)),
        path = text(word(2)),
        flags = %format_args!("{flags:#x}"),
        ?is,
        "movie opened"
    );
    film
}
