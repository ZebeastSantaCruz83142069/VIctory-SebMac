//! mac (`VICTORY_ROAD_NORMAL_BIAS=<n>`, off by default): the concrete road of
//! the bridge decks with its normal maps read `n` levels softer.
//!
//! The grooves of that concrete are in the normal maps of its four layers, a
//! few texels wide. Seen at a grazing angle they alias, and what a headlight
//! makes of the aliased normals is curved rings on the road that move with
//! the car. A highlight is not linear in the normal, so no upscaler averages
//! that away as it does a colour's.
//!
//! The finding is vodka-macos's (1951ae2 and 31f7b40, GPL-3.0,
//! `shaders/replace/d4f7cbbbf181e452.pixel.hlsl`): the program and which four
//! of its reads make the rings. Their fix takes back the title's own bias of
//! its material samplers there. Ours never applies that bias, so the same
//! number would change nothing here: `n` goes on from the level the render
//! size calls for. Each of the four `image_sample` becomes `image_sample_b`
//! with bias `n`: the level of a read whose gradients are 2^n times as long.
//!
//! The change is made in the program's console code, in its container, before
//! a [`crate::pipeline`] shader keeps it: the translator and its cache's key
//! are untouched, so every other program is read from the cache as before, and
//! this one has an entry of its own for each `n`. Only the container with the
//! hash below is changed, and only if the words at each place are the ones
//! expected; the log says which.

use std::borrow::Cow;
use std::sync::OnceLock;

/// The four-layer ground material's pixel program (its BLAKE3's start).
const PROGRAM: &str = "d4f7cbbbf181e452";

/// The code's length in bytes.
const CODE_LEN: usize = 31424;

// Verify the prologue and four samples by digest. Keep the title's instructions
// in the local container, out of the source and tests.
const EXPECTED: &str = "8d0ccef2aaa22272e7f574ff26acf739f76ac46cc0e984796fbc6a479915483f";
const READS: [usize; 4] = [0x4908, 0x4f54, 0x55a4, 0x5bc0];
const FREE: u32 = 111;
const S_NOP: u32 = 0xBF80_0000;

/// `image_sample` with the bias in v111 before its coordinates
/// (`image_sample_b`, opcode 0x25 for 0x20): as long as it was.
fn biased([w0, w1, w2]: [u32; 3]) -> [u32; 3] {
    [w0 & !(0x7F << 18) | 0x25 << 18, w1 & !0xFF | FREE, w2 << 8 | w1 & 0xFF]
}

/// The switch's value: levels, over 0 and at most 4. `None`: off.
fn rule(value: Option<&str>) -> Result<Option<f32>, ()> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else { return Ok(None) };
    match value.parse::<f32>() {
        Ok(0.0) => Ok(None),
        Ok(n) if n > 0.0 && n <= 4.0 => Ok(Some(n)),
        _ => Err(()),
    }
}

fn bias() -> Option<f32> {
    static BIAS: OnceLock<Option<f32>> = OnceLock::new();
    *BIAS.get_or_init(|| {
        let value = std::env::var("VICTORY_ROAD_NORMAL_BIAS").ok();
        let n = rule(value.as_deref()).unwrap_or_else(|()| {
            tracing::warn!(value, "VICTORY_ROAD_NORMAL_BIAS: not a number of levels from 0 to 4: off");
            None
        });
        if let Some(n) = n {
            tracing::info!("VICTORY_ROAD_NORMAL_BIAS={n}: the concrete road's normal maps are read {n} levels softer, a line when its program is met");
        }
        n
    })
}

/// The container to keep for the one passed, whose BLAKE3 is `digest`: itself,
/// or with the switch on and for the one program, its changed copy.
pub(crate) fn container<'a>(bytes: &'a [u8], digest: &blake3::Hash) -> Cow<'a, [u8]> {
    let Some(n) = bias() else { return Cow::Borrowed(bytes) };
    if !digest.to_hex().starts_with(PROGRAM) {
        return Cow::Borrowed(bytes);
    }
    match with_code(bytes, |code| soften(code, n)) {
        Ok(changed) => {
            tracing::info!(program = PROGRAM, n, "VICTORY_ROAD_NORMAL_BIAS: the fix is applied: four reads of normal maps");
            Cow::Owned(changed)
        }
        Err(why) => {
            tracing::warn!(program = PROGRAM, why, "VICTORY_ROAD_NORMAL_BIAS: NOT applied");
            Cow::Borrowed(bytes)
        }
    }
}

/// The program's code with its four reads `n` levels softer.
fn soften(code: &mut [u8], n: f32) -> Result<(), &'static str> {
    if code.len() != CODE_LEN {
        return Err("the code's length is another");
    }
    if signature(code).to_hex().as_str() != EXPECTED {
        return Err("unexpected prologue or sample instructions");
    }
    rewrite(code, n);
    Ok(())
}

fn signature(code: &[u8]) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    hash.update(&code[..36]);
    for at in READS {
        hash.update(&code[at..at + 12]);
    }
    hash.finalize()
}

fn rewrite(code: &mut [u8], n: f32) {
    // Move the three initial operations over the two padding instructions.
    // Set the free register only after whole-quad mode has been entered.
    code.copy_within(24..36, 0);
    let set = 0x7E00_02FF | FREE << 17;
    for (slot, word) in code[12..36].chunks_exact_mut(4).zip([set, n.to_bits(), S_NOP, S_NOP, S_NOP, S_NOP]) {
        slot.copy_from_slice(&word.to_le_bytes());
    }
    for at in READS {
        let sample = &mut code[at..at + 12];
        let words = [0, 4, 8].map(|i| u32::from_le_bytes(sample[i..i + 4].try_into().unwrap()));
        for (slot, word) in sample.chunks_exact_mut(4).zip(biased(words)) {
            slot.copy_from_slice(&word.to_le_bytes());
        }
    }
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?) as usize)
}

fn u64_at(b: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?)).ok()
}

/// A copy of `container` whose pixel program's code `edit` has changed and
/// whose count of vector registers takes in [`FREE`]. The layout is
/// `victory_shader::native`'s. The packed code goes behind its part's data and
/// the part's index names it there, so nothing else in the container moves
/// but the parts after it.
fn with_code(container: &[u8], edit: impl FnOnce(&mut [u8]) -> Result<(), &'static str>) -> Result<Vec<u8>, &'static str> {
    const SHAPE: &str = "the container has another layout";
    let count = u32_at(container, 0x1C).ok_or(SHAPE)?;
    if count > container.len().saturating_sub(0x20) / 4 { return Err(SHAPE); }
    let part = (0..count)
        .filter_map(|i| u32_at(container, 0x20 + 4 * i))
        .find(|&at| container.get(at..at + 4) == Some(b"DXIL"))
        .ok_or(SHAPE)?;
    let len = u32_at(container, part + 4).ok_or(SHAPE)?;
    let data = container.get(part + 8..part + 8 + len).ok_or(SHAPE)?;
    if data.get(0x18..0x1C) != Some(b"XDAT") {
        return Err(SHAPE);
    }
    // The index's entry of the native code (kind 0x0d).
    let entry = (0..u32_at(data, 0x1C).ok_or(SHAPE)?.min(64))
        .map(|i| 0x24 + 12 * i)
        .find(|&at| u32_at(data, at) == Some(0x0D))
        .ok_or(SHAPE)?;
    let blob = u32_at(data, entry + 4)
        .zip(u32_at(data, entry + 8))
        .and_then(|(at, size)| data.get(at..at.checked_add(size)?))
        .filter(|b| b.starts_with(b"XBCH"))
        .ok_or(SHAPE)?;
    let (packed, unpacked) = u64_at(blob, 8).zip(u64_at(blob, 16)).ok_or(SHAPE)?;
    let stream = blob.get(0x18..).and_then(|b| b.get(..packed)).ok_or(SHAPE)?;
    let mut native = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(stream, unpacked.min(1 << 24)).map_err(|_| SHAPE)?;
    // Its payload, the pixel program's record there, the code the record names.
    let payload = native.get_mut(0x10..).ok_or(SHAPE)?;
    let record = u64_at(payload, 0x30).ok_or(SHAPE)?;
    let (at, size) = u64_at(payload, record).zip(record.checked_add(8).and_then(|r| u64_at(payload, r))).ok_or(SHAPE)?;
    edit(at.checked_add(size).and_then(|end| payload.get_mut(at..end)).ok_or(SHAPE)?)?;
    let registers = u32_at(payload, record + 0x50).ok_or(SHAPE)? as u32;
    let registers = registers & !0x3FF | (registers & 0x3FF).max(FREE + 1);
    payload[record + 0x50..][..4].copy_from_slice(&registers.to_le_bytes());

    let stream = miniz_oxide::deflate::compress_to_vec_zlib(&native, 6);
    let mut new = data.to_vec();
    new.resize(len.next_multiple_of(8), 0);
    let blob_at = new.len();
    new.extend_from_slice(&blob[..8]);
    new.extend_from_slice(&(stream.len() as u64).to_le_bytes());
    new.extend_from_slice(&(native.len() as u64).to_le_bytes());
    new.extend_from_slice(&stream);
    new.resize(new.len().next_multiple_of(8), 0);
    let blob_len = 0x18 + stream.len();
    new[entry + 4..][..4].copy_from_slice(&(blob_at as u32).to_le_bytes());
    new[entry + 8..][..4].copy_from_slice(&(blob_len as u32).to_le_bytes());

    let grown = new.len() - len;
    let mut out = container[..part + 4].to_vec();
    out.extend_from_slice(&(new.len() as u32).to_le_bytes());
    out.extend_from_slice(&new);
    out.extend_from_slice(&container[part + 8 + len..]);
    let total = u32_at(container, 0x18).ok_or(SHAPE)? + grown;
    out[0x18..0x1C].copy_from_slice(&(total as u32).to_le_bytes());
    for i in 0..count {
        let slot = 0x20 + 4 * i;
        let at = u32_at(container, slot).ok_or(SHAPE)?;
        if at > part {
            out[slot..slot + 4].copy_from_slice(&((at + grown) as u32).to_le_bytes());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_from_0_to_4_and_0_is_off() {
        for off in [None, Some(""), Some("0"), Some("0.0"), Some(" 0 ")] {
            assert_eq!(rule(off), Ok(None), "{off:?}");
        }
        assert_eq!(rule(Some("1")), Ok(Some(1.0)));
        assert_eq!(rule(Some("1.585")), Ok(Some(1.585)));
        for wrong in ["-1", "5", "on", "NaN", "inf"] {
            assert_eq!(rule(Some(wrong)), Err(()), "{wrong}");
        }
    }

    #[test]
    fn only_the_prologue_and_four_samples_change() {
        // Synthetic instructions with different coordinate registers.
        let plain = (0..CODE_LEN).map(|i| i as u8).collect::<Vec<_>>();
        let mut soft = plain.clone();
        rewrite(&mut soft, 1.5);
        assert_ne!(signature(&soft), signature(&plain));
        assert_eq!(&soft[..12], &plain[24..36]);
        assert_eq!(&soft[16..20], &1.5_f32.to_le_bytes());
        for at in READS {
            assert_eq!(soft[at + 4], FREE as u8);
            assert_eq!(soft[at + 8], plain[at + 4]);
            assert_eq!(soft[at + 9], plain[at + 8]);
            assert_eq!(u32_at(&soft, at).unwrap() >> 18 & 127, 0x25);
            soft[at..at + 12].copy_from_slice(&plain[at..at + 12]);
        }
        assert_eq!(&soft[36..], &plain[36..]);
    }

    #[test]
    fn other_code_is_left_alone() {
        let mut other = vec![0u8; CODE_LEN];
        assert!(soften(&mut other[4..], 1.0).is_err());
        let before = other.clone();
        assert!(soften(&mut other, 1.0).is_err());
        assert_eq!(other, before);
        let bytes = b"any other program";
        assert!(matches!(container(bytes, &blake3::hash(bytes)), Cow::Borrowed(_)));
        assert!(with_code(bytes, |_| Ok(())).is_err());
    }

    /// The title's own program (`VICTORY_TEST_MESH_DIR`, a folder of dumps with
    /// `<hash>.pixel.cdxil`): its changed container still parses, everything the
    /// translator reads of it but the code and the register count is the same,
    /// and both translate. With `VICTORY_TEST_DUMP_DIR` both translations are
    /// written there, to be compared as text.
    #[test]
    #[ignore = "needs VICTORY_TEST_MESH_DIR"]
    fn the_titles_program_translates_with_four_softer_reads() {
        let Some(dir) = std::env::var_os("VICTORY_TEST_MESH_DIR") else { return };
        let bytes = std::fs::read(std::path::Path::new(&dir).join(format!("{PROGRAM}.pixel.cdxil"))).expect("the program's dump");
        assert!(blake3::hash(&bytes).to_hex().starts_with(PROGRAM));
        let native = |bytes: &[u8]| {
            let c = victory_shader::Container::parse(bytes).unwrap();
            let kinds: Vec<_> = c.parts.iter().map(|p| p.fourcc).collect();
            let others: Vec<Vec<u8>> = c.parts.iter().filter(|p| p.fourcc != victory_shader::FourCC::DXIL).map(|p| p.data.to_vec()).collect();
            let mut all = victory_shader::native_programs(c.part(victory_shader::FourCC::DXIL).unwrap().data).unwrap();
            assert_eq!(all.len(), 1);
            (kinds, others, all.remove(0))
        };
        let options = crate::shader_cache::runtime_options();
        // As a run translates it: with what the switches say of a container by its own hash.
        let translate = |bytes: &[u8]| crate::shader_cache::host_shader_with(bytes, options).0.expect("translates");
        let (kinds, others, was) = native(&bytes);
        let plain = translate(&bytes);
        let out = std::env::var_os("VICTORY_TEST_DUMP_DIR").map(std::path::PathBuf::from);
        let dump = |name: &str, dxil: &[u8]| {
            if let Some(out) = &out {
                std::fs::write(out.join(name), dxil).expect("written");
            }
        };
        dump("plain.dxil", &plain.dxil);
        for n in [1.0f32, 1.585, 2.0] {
            let changed = with_code(&bytes, |code| soften(code, n)).unwrap();
            let (k, o, mut is) = native(&changed);
            assert_eq!((&k, &o), (&kinds, &others));
            let mut code = was.code.clone();
            soften(&mut code, n).unwrap();
            assert!(is.code == code, "the code is the edited one");
            assert_eq!((is.vgprs, was.vgprs), (112, 111));
            (is.code, is.vgprs) = (was.code.clone(), was.vgprs);
            assert_eq!(is, was, "nothing else of the program changed");
            let soft = translate(&changed);
            assert_ne!(soft.dxil, plain.dxil);
            assert_eq!(soft.user_data, plain.user_data);
            dump(&format!("soft-{n}.dxil"), &soft.dxil);
            println!("n {n}: container {} -> {} bytes, translation {} -> {} bytes", bytes.len(), changed.len(), plain.dxil.len(), soft.dxil.len());
        }
    }
}
