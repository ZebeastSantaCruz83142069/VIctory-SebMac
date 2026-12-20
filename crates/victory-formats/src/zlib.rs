//! zlib streams (RFC 1950) inflated whole into a caller's buffer, as
//! hardware decompression takes them: the whole source in memory, the
//! destination sized by the title.
//!
//! Two inflaters give the same bytes: [`Inflater::Miniz`] (`miniz_oxide`,
//! pure Rust, what VIctory always used) and [`Inflater::Libdeflate`]
//! (libdeflate, C, MIT: whole-buffer only, with wider table lookups and
//! word copies). Either may skip the Adler-32 check of the inflated bytes.
//!
//! A stream that ends short of the buffer passes and returns its length.
//! The two inflaters then differ past that length: miniz leaves the rest
//! of the buffer as it was, libdeflate may have written up to
//! [`LIBDEFLATE_OVERRUN`] bytes past it (its fast loop copies whole words
//! and only ever runs that far from the buffer's end). Errors leave the
//! buffer partly written by either.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;

use libdeflate_sys as sys;

/// Which inflater runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inflater {
    Miniz,
    Libdeflate,
}

impl Inflater {
    pub fn name(self) -> &'static str {
        match self {
            Inflater::Miniz => "miniz",
            Inflater::Libdeflate => "libdeflate",
        }
    }

    /// `miniz` or `libdeflate`, as a switch spells them.
    pub fn parse(name: &str) -> Option<Inflater> {
        match name.trim() {
            "miniz" => Some(Inflater::Miniz),
            "libdeflate" => Some(Inflater::Libdeflate),
            _ => None,
        }
    }
}

/// How to inflate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub inflater: Inflater,
    /// Compare the stream's Adler-32 with the inflated bytes.
    pub check_adler: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            inflater: Inflater::Miniz,
            check_adler: true,
        }
    }
}

/// Bytes past a short stream's end that libdeflate may have written: 4
/// literals, a longest match (258) and its copy's overrun (47), the bound
/// `FASTLOOP_MAX_BYTES_WRITTEN` of libdeflate 1.27's `deflate_decompress.c`.
pub const LIBDEFLATE_OVERRUN: usize = 4 + 258 + 47;

/// Why a stream did not inflate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// `miniz_oxide`'s status, as it names it.
    Miniz(miniz_oxide::inflate::TINFLStatus),
    /// Bad header, bad data, a bad Adler-32 or a truncated stream.
    BadData,
    /// The stream inflates to more than the buffer holds.
    NoSpace,
    /// libdeflate could not allocate its decompressor.
    NoMemory,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Miniz(status) => write!(f, "miniz: {status:?}"),
            Error::BadData => f.write_str("libdeflate: bad data"),
            Error::NoSpace => f.write_str("libdeflate: the stream does not fit"),
            Error::NoMemory => f.write_str("libdeflate: no memory for a decompressor"),
        }
    }
}

impl std::error::Error for Error {}

/// Inflates the zlib stream at the start of `source` into `out`, returning
/// the bytes written. Bytes after the stream's Adler-32 are ignored.
pub fn inflate(source: &[u8], out: &mut [u8], options: Options) -> Result<usize, Error> {
    match options.inflater {
        Inflater::Miniz => miniz_oxide::inflate::decompress_slice_iter_to_slice(
            out,
            std::iter::once(source),
            true,
            !options.check_adler,
        )
        .map_err(Error::Miniz),
        Inflater::Libdeflate => {
            with_decompressor(|d| libdeflate(d, source, out, options.check_adler))
        }
    }
}

/// zlib's 2-byte header and 4-byte Adler-32.
const ZLIB_HEADER: usize = 2;
const ZLIB_FOOTER: usize = 4;

fn libdeflate(
    d: NonNull<sys::libdeflate_decompressor>,
    source: &[u8],
    out: &mut [u8],
    check_adler: bool,
) -> Result<usize, Error> {
    let (mut read, mut written) = (0usize, 0usize);
    let result = if check_adler {
        // SAFETY: `d` is this thread's live decompressor; the pointers and
        // lengths are the two slices'; libdeflate writes only within `out`.
        unsafe {
            sys::libdeflate_zlib_decompress_ex(
                d.as_ptr(),
                source.as_ptr().cast::<c_void>(),
                source.len(),
                out.as_mut_ptr().cast::<c_void>(),
                out.len(),
                &mut read,
                &mut written,
            )
        }
    } else {
        // libdeflate's own zlib wrapper without the Adler-32 comparison:
        // the same header checks, the DEFLATE data bounded to leave room
        // for the 4 footer bytes, which must be there but are not read.
        if source.len() < ZLIB_HEADER + ZLIB_FOOTER || !header_ok(source[0], source[1]) {
            return Err(Error::BadData);
        }
        let body = &source[ZLIB_HEADER..source.len() - ZLIB_FOOTER];
        // SAFETY: as above, with `body` for the source.
        unsafe {
            sys::libdeflate_deflate_decompress_ex(
                d.as_ptr(),
                body.as_ptr().cast::<c_void>(),
                body.len(),
                out.as_mut_ptr().cast::<c_void>(),
                out.len(),
                &mut read,
                &mut written,
            )
        }
    };
    match result {
        sys::libdeflate_result_LIBDEFLATE_SUCCESS => Ok(written),
        sys::libdeflate_result_LIBDEFLATE_INSUFFICIENT_SPACE => Err(Error::NoSpace),
        _ => Err(Error::BadData),
    }
}

/// The header checks of zlib, miniz and libdeflate alike: the check bits,
/// method 8 (DEFLATE), a window of at most 32 KiB, no preset dictionary.
fn header_ok(cmf: u8, flg: u8) -> bool {
    ((u16::from(cmf) << 8) | u16::from(flg)) % 31 == 0
        && cmf & 0x0f == 8
        && cmf >> 4 <= 7
        && flg & 0x20 == 0
}

/// A libdeflate decompressor (about 11 KiB of tables), one per thread.
struct Decompressor(NonNull<sys::libdeflate_decompressor>);

impl Drop for Decompressor {
    fn drop(&mut self) {
        // SAFETY: allocated by `libdeflate_alloc_decompressor`, freed once.
        unsafe { sys::libdeflate_free_decompressor(self.0.as_ptr()) }
    }
}

fn with_decompressor<T>(
    run: impl FnOnce(NonNull<sys::libdeflate_decompressor>) -> Result<T, Error>,
) -> Result<T, Error> {
    thread_local! {
        static DECOMPRESSOR: RefCell<Option<Decompressor>> = const { RefCell::new(None) };
    }
    DECOMPRESSOR.with(|cell| {
        let mut slot = cell.borrow_mut();
        let d = match slot.as_ref() {
            Some(d) => d.0,
            None => {
                // SAFETY: no arguments; null means no memory.
                let d = NonNull::new(unsafe { sys::libdeflate_alloc_decompressor() })
                    .ok_or(Error::NoMemory)?;
                *slot = Some(Decompressor(d));
                d
            }
        };
        run(d)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Options; 4] = [
        Options {
            inflater: Inflater::Miniz,
            check_adler: true,
        },
        Options {
            inflater: Inflater::Miniz,
            check_adler: false,
        },
        Options {
            inflater: Inflater::Libdeflate,
            check_adler: true,
        },
        Options {
            inflater: Inflater::Libdeflate,
            check_adler: false,
        },
    ];

    /// A deterministic generator: synthetic data only, never the title's.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }
    }

    /// Plain data of several kinds: noise, zeros, text-like runs, repeats
    /// at every distance up to the 32 KiB window, and a mix.
    fn plains() -> Vec<(String, Vec<u8>)> {
        let mut lcg = Lcg(0x5eed);
        let mut out = Vec::new();
        out.push(("empty".into(), Vec::new()));
        out.push(("one byte".into(), vec![7]));
        for len in [1usize << 10, 100_000, 1 << 20] {
            let noise: Vec<u8> = (0..len).map(|_| lcg.next() as u8).collect();
            out.push((format!("noise {len}"), noise));
            out.push((format!("zeros {len}"), vec![0; len]));
            let words: [&[u8]; 8] = [
                b"vertex ",
                b"index ",
                b"0.000 ",
                b"texture ",
                b"\n",
                b"mip ",
                b"1024 ",
                b"{} ",
            ];
            let mut text = Vec::with_capacity(len);
            while text.len() < len {
                text.extend_from_slice(words[(lcg.next() % 8) as usize]);
            }
            text.truncate(len);
            out.push((format!("text {len}"), text));
            // Matches at short and far distances, lengths 3 to 258 and
            // over, between literal noise: every copy path of both.
            let mut far = Vec::with_capacity(len);
            while far.len() < len {
                let back = [1usize, 2, 3, 7, 8, 16, 31, 64, 255, 4096, 32_767, 32_768]
                    [(lcg.next() % 12) as usize];
                let run = 3 + (lcg.next() % 300) as usize;
                if far.len() >= back {
                    for _ in 0..run {
                        let b = far[far.len() - back];
                        far.push(b);
                    }
                }
                for _ in 0..(lcg.next() % 20) {
                    far.push(lcg.next() as u8);
                }
            }
            far.truncate(len);
            out.push((format!("matches {len}"), far));
            // Texture-like: 16-byte blocks from a small palette.
            let blocks: Vec<[u8; 16]> = (0..64)
                .map(|_| std::array::from_fn(|_| lcg.next() as u8))
                .collect();
            let mut tex = Vec::with_capacity(len);
            while tex.len() < len {
                tex.extend_from_slice(&blocks[(lcg.next() % 64) as usize]);
            }
            tex.truncate(len);
            out.push((format!("blocks {len}"), tex));
        }
        out
    }

    /// zlib streams of `plain` from both compressors at several levels:
    /// stored, fixed and dynamic Huffman blocks, short and long blocks.
    fn streams(plain: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for level in [0u8, 1, 6, 10] {
            out.push((
                format!("miniz {level}"),
                miniz_oxide::deflate::compress_to_vec_zlib(plain, level),
            ));
        }
        for level in [0, 1, 6, 9] {
            out.push((format!("libdeflate {level}"), libdeflate_zlib(plain, level)));
        }
        out
    }

    /// Every plain with its streams, made once for all the tests.
    type Case = (String, Vec<u8>, Vec<(String, Vec<u8>)>);

    fn cases() -> &'static [Case] {
        static CASES: std::sync::OnceLock<Vec<Case>> = std::sync::OnceLock::new();
        CASES.get_or_init(|| {
            plains()
                .into_iter()
                .map(|(what, plain)| {
                    let streams = streams(&plain);
                    (what, plain, streams)
                })
                .collect()
        })
    }

    fn libdeflate_zlib(plain: &[u8], level: i32) -> Vec<u8> {
        // SAFETY: a fresh compressor, the slices' own pointers and lengths,
        // freed once.
        unsafe {
            let c = sys::libdeflate_alloc_compressor(level);
            assert!(!c.is_null());
            let mut out = vec![0u8; sys::libdeflate_zlib_compress_bound(c, plain.len())];
            let n = sys::libdeflate_zlib_compress(
                c,
                plain.as_ptr().cast(),
                plain.len(),
                out.as_mut_ptr().cast(),
                out.len(),
            );
            sys::libdeflate_free_compressor(c);
            assert!(n > 0);
            out.truncate(n);
            out
        }
    }

    /// What `inflate` gives into a buffer of `len` bytes filled with 0xa5.
    fn run(source: &[u8], len: usize, options: Options) -> (Result<usize, Error>, Vec<u8>) {
        let mut out = vec![0xa5u8; len];
        let result = inflate(source, &mut out, options);
        (result, out)
    }

    /// The old call, byte for byte: what dstorage always ran.
    fn old(source: &[u8], len: usize) -> (Result<usize, Error>, Vec<u8>) {
        let mut out = vec![0xa5u8; len];
        let result = miniz_oxide::inflate::decompress_slice_iter_to_slice(
            &mut out,
            std::iter::once(source),
            true,
            false,
        )
        .map_err(Error::Miniz);
        (result, out)
    }

    #[test]
    fn every_inflater_gives_the_old_bytes_into_an_exact_buffer() {
        let mut checked = 0;
        for (what, plain, streams) in cases() {
            for (how, stream) in streams {
                let (want, want_out) = old(stream, plain.len());
                assert_eq!(want, Ok(plain.len()), "{what}, {how}");
                assert!(want_out == *plain, "{what}, {how}");
                for options in ALL {
                    let (got, out) = run(stream, plain.len(), options);
                    assert_eq!(got, want, "{what}, {how}, {options:?}");
                    assert!(out == want_out, "{what}, {how}, {options:?}: bytes differ");
                    checked += 1;
                }
            }
        }
        assert!(checked > 100);
    }

    #[test]
    fn a_short_stream_passes_with_the_same_bytes() {
        for (what, plain, streams) in cases() {
            for (how, stream) in streams {
                for extra in [1usize, 47, 1000, 70_000] {
                    let len = plain.len() + extra;
                    let (want, want_out) = old(stream, len);
                    assert_eq!(want, Ok(plain.len()), "{what}, {how}");
                    assert!(want_out[..plain.len()] == plain[..], "{what}, {how}");
                    for options in ALL {
                        let (got, out) = run(stream, len, options);
                        assert_eq!(got, want, "{what}, {how}, +{extra}, {options:?}");
                        assert!(
                            out[..plain.len()] == plain[..],
                            "{what}, {how}, +{extra}, {options:?}"
                        );
                        // Past the stream: untouched by miniz, and by
                        // libdeflate beyond its bound.
                        let untouched = match options.inflater {
                            Inflater::Miniz => plain.len(),
                            Inflater::Libdeflate => (plain.len() + LIBDEFLATE_OVERRUN).min(len),
                        };
                        assert!(
                            out[untouched..].iter().all(|&b| b == 0xa5),
                            "{what}, {how}, +{extra}, {options:?}: wrote past its bound"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_buffer_too_small_fails_for_all() {
        for (what, plain, streams) in cases() {
            if plain.is_empty() {
                continue;
            }
            for (how, stream) in streams {
                for short in [1usize, plain.len() / 2, plain.len()]
                    .into_iter()
                    .filter(|&s| s > 0)
                {
                    let len = plain.len() - short;
                    assert!(old(stream, len).0.is_err(), "{what}, {how}, -{short}");
                    for options in ALL {
                        assert!(
                            run(stream, len, options).0.is_err(),
                            "{what}, {how}, -{short}, {options:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_bad_adler_fails_only_when_checked() {
        let plain = &plains()[4].1;
        for (how, mut stream) in streams(plain) {
            let last = stream.len() - 1;
            stream[last] ^= 1;
            assert!(old(&stream, plain.len()).0.is_err(), "{how}");
            for options in ALL {
                let (got, out) = run(&stream, plain.len(), options);
                if options.check_adler {
                    assert!(got.is_err(), "{how}, {options:?}");
                } else {
                    assert_eq!(got, Ok(plain.len()), "{how}, {options:?}");
                    assert!(out == *plain, "{how}, {options:?}");
                }
            }
        }
    }

    #[test]
    fn trailing_bytes_are_ignored_and_a_cut_footer_fails() {
        let plain = &plains()[5].1;
        for (how, stream) in streams(plain) {
            let mut longer = stream.clone();
            longer.extend_from_slice(&[0x55; 64]);
            for options in ALL {
                assert_eq!(
                    run(&longer, plain.len(), options).0,
                    Ok(plain.len()),
                    "{how}, {options:?}"
                );
            }
            for cut in 1..=4 {
                let source = &stream[..stream.len() - cut];
                assert!(old(source, plain.len()).0.is_err(), "{how}, -{cut}");
                for options in ALL {
                    assert!(
                        run(source, plain.len(), options).0.is_err(),
                        "{how}, -{cut}, {options:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn bad_headers_and_corrupt_data_fail_for_all() {
        let plain = &plains()[6].1;
        let stream = miniz_oxide::deflate::compress_to_vec_zlib(plain, 6);
        let bad = [
            // Check bits, method, window, preset dictionary.
            [&[0x78, 0x9d], &stream[2..]].concat(),
            [&[0x77, 0x85], &stream[2..]].concat(),
            [&[0x88, 0x98], &stream[2..]].concat(),
            [&[0x78, 0xbb], &stream[2..]].concat(),
            // Too short to be a stream.
            stream[..5].to_vec(),
            Vec::new(),
        ];
        for (i, source) in bad.iter().enumerate() {
            assert!(old(source, plain.len()).0.is_err(), "bad {i}");
            for options in ALL {
                assert!(
                    run(source, plain.len(), options).0.is_err(),
                    "bad {i}, {options:?}"
                );
            }
        }
        // Flipped bits in the DEFLATE data, the Adler-32 checked: where
        // both pass, the bytes are the same. They may disagree on passing
        // where a flip leaves an unused Huffman code incomplete (libdeflate
        // refuses such codes, miniz does not); a written stream never has one.
        let mut lcg = Lcg(9);
        let mut disagree = 0;
        for _ in 0..300 {
            let mut source = stream.clone();
            let at = 2 + (lcg.next() as usize) % (source.len() - 6);
            source[at] ^= 1 << (lcg.next() % 8);
            let (want, want_out) = old(&source, plain.len());
            let (got, out) = run(
                &source,
                plain.len(),
                Options {
                    inflater: Inflater::Libdeflate,
                    check_adler: true,
                },
            );
            if want.is_ok() && got.is_ok() {
                assert_eq!(want, got, "bit at {at}");
                assert!(out == want_out, "bit at {at}");
            } else if want.is_ok() != got.is_ok() {
                disagree += 1;
                eprintln!("bit at {at}: miniz {want:?}, libdeflate {got:?}");
            }
        }
        assert!(disagree < 30, "{disagree} of 300 flips judged differently");
    }

    #[test]
    fn each_thread_has_its_decompressor() {
        let plain = plains().swap_remove(9).1;
        let stream = libdeflate_zlib(&plain, 6);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..20 {
                        let (got, out) = run(&stream, plain.len(), ALL[2]);
                        assert_eq!(got, Ok(plain.len()));
                        assert!(out == plain);
                    }
                });
            }
        });
    }

    #[test]
    fn switch_names() {
        assert_eq!(Inflater::parse("libdeflate"), Some(Inflater::Libdeflate));
        assert_eq!(Inflater::parse(" miniz\n"), Some(Inflater::Miniz));
        assert_eq!(Inflater::parse("zlib"), None);
        assert_eq!(Options::default(), ALL[0]);
    }
}
