//! One more read of a file stream that would not inflate, after
//! Animacustoms/ZverDVD v0.6.5 and larp 1d6b05b7 (GPL-3.0-or-later).
//! Use the original open file, the same staging budget and a checked
//! decoder. Only a complete retry can replace the first attempt's bytes.

use super::{HRESULT, MEMORY_SOURCE, OnceLock, Request, STAGING, Scheduler, ZLIB, zlib};

pub(super) fn when_enabled() -> Option<&'static Scheduler> {
    static ON: OnceLock<bool> = OnceLock::new();
    let enabled = *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_REREAD").is_some_and(|v| v == "1"));
    if enabled { super::scheduler() } else { None }
}

/// Nothing extra on a successful inflate. In particular a valid short
/// stream is still accepted the first time, as before.
pub(super) fn inflate<'a>(
    request: &Request,
    source: &[u8],
    out: &mut [u8],
    cache_tried: bool,
    enabled: impl FnOnce() -> Option<&'a Scheduler>,
) -> Result<usize, HRESULT> {
    super::inflate(source, out).or_else(|first| {
        if cache_tried || request.options & (ZLIB | MEMORY_SOURCE) != ZLIB {
            return Err(first);
        }
        let scheduler = enabled().ok_or(first)?;
        retry(scheduler, request, source, out).ok_or(first)
    })
}

/// The worker already has its input and any intermediate charged. Never
/// wait for space while holding them, or hold the scheduler during I/O.
struct Spare<'a> {
    scheduler: &'a Scheduler,
    bytes: u64,
}

impl<'a> Spare<'a> {
    fn take(scheduler: &'a Scheduler, bytes: usize) -> Option<Self> {
        let bytes = bytes as u64;
        let mut lanes = scheduler.lock();
        let staged = lanes.staged.checked_add(bytes)?;
        if bytes > STAGING || staged > lanes.staging {
            return None;
        }
        lanes.staged = staged;
        Some(Self { scheduler, bytes })
    }
}

impl Drop for Spare<'_> {
    fn drop(&mut self) {
        let mut lanes = self.scheduler.lock();
        lanes.staged -= self.bytes;
        if std::mem::take(&mut lanes.starved) {
            self.scheduler.work.notify_all();
        }
    }
}

#[cold]
fn retry(scheduler: &Scheduler, request: &Request, source: &[u8], out: &mut [u8]) -> Option<usize> {
    if request.source.is_null() || source.is_empty() || out.is_empty() || source.len() != request.source_size as usize {
        return None;
    }
    let size = source.len().checked_add(out.len())?;
    let _spare = Spare::take(scheduler, size)?;
    let mut scratch = Vec::new();
    scratch.try_reserve_exact(size).ok()?;
    scratch.resize(size, 0);
    let (again, data) = scratch.split_at_mut(source.len());
    // Count the attempt only after staging and allocation succeeded.
    super::stats::file_retry();
    super::read_into(request, again).ok()?;
    let options = zlib::Options { check_adler: true, ..super::inflate_options() };
    let recovered = zlib::inflate(again, data, options).is_ok_and(|n| n == data.len());
    tracing::warn!(recovered, changed = again != source, "dstorage: second try after a failed file inflate");
    if !recovered {
        return None;
    }
    out.copy_from_slice(data);
    Some(out.len())
}
