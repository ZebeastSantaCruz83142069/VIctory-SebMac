//! The Mac line's translation switches (`victory_shader::emit::Options`,
//! `lower::mac` there): read once from the environment, and part of the
//! shader cache key ([`key`], used by `shader_cache`), so translations made
//! with and without one never mix. The rules are here, outside the
//! Windows-only shader cache, so that their tests run on any host.

#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::OnceLock;

/// Whether pixel programs that ask for the depth test before the shader
/// get DXIL's early depth-stencil flag
/// (`victory_shader::emit::Options::early_depth`): by default under Wine
/// (`wine`), where the title's see-through pre-pass is the cost of a frame
/// and hidden fragments ran it. `VICTORY_EARLY_DEPTH=0` or `1` overrides.
pub(crate) fn early_depth(wine: bool) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_EARLY_DEPTH").ok().as_deref(), wine);
        tracing::info!(
            on,
            "VICTORY_EARLY_DEPTH: pixel programs that ask for the depth test first get the early depth-stencil flag"
        );
        on
    })
}

/// Which lanes stay out of the lock loop of a 64-bit image atomic
/// (`victory_shader::emit::Options::atomic_lock_helpers` and
/// `atomic_lock_keys`; they act only where atomic locks are on): by default
/// under Wine (`wine`) both the helper lanes of pixel programs and the lanes
/// whose `umax` key is below the texel's. `VICTORY_ATOMIC_LOCK_WRITERS=0`:
/// every lane takes the lock, as before; `helpers`: only helper lanes stay
/// out; `1`: both, anywhere.
pub(crate) fn lock_writers(wine: bool) -> [bool; 2] {
    static ON: OnceLock<[bool; 2]> = OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("VICTORY_ATOMIC_LOCK_WRITERS").ok();
        let [helpers, keys] = writers(value.as_deref(), wine);
        tracing::info!(
            helpers,
            keys,
            "VICTORY_ATOMIC_LOCK_WRITERS: lanes that cannot change the texel stay out of the lock loop of 64-bit image atomics"
        );
        [helpers, keys]
    })
}

/// Which parts of the quicker heap sync are on (`crate::descriptor::sync_heaps`
/// makes 25,000 to 40,000 host descriptor slots again in a world frame, on
/// the submitting thread): the heap census in hash maps
/// (`crate::census_maps`), and buffer shader views made from one lookup
/// (`crate::descriptor::host`, "quick"). By default both under Wine (`wine`
/// says whether; asked once), where a frame's CPU part is the cost.
/// `VICTORY_QUICK_SYNC=0`: neither, as before; `maps` or `views`: that part
/// alone; `1`: both, anywhere. Neither changes what a slot shows.
///
/// mac: `VICTORY_AB=VICTORY_QUICK_SYNC` (`crate::ab`) flips the views part
/// only (read once a heap sync pass); the maps are how a census is made.
pub(crate) fn quick_sync(wine: impl Fn() -> bool) -> [bool; 2] {
    static ON: OnceLock<[bool; 2]> = OnceLock::new();
    let [maps, views] = *ON.get_or_init(|| {
        let value = std::env::var("VICTORY_QUICK_SYNC").ok();
        let [maps, views] = quick(value.as_deref(), wine());
        tracing::info!(
            maps,
            views,
            "VICTORY_QUICK_SYNC: the heap census in hash maps, buffer shader views of a heap sync made from one lookup"
        );
        [maps, views]
    });
    [maps, crate::ab::flag("VICTORY_QUICK_SYNC", views, |v| quick(Some(v), wine())[1])]
}

/// [`quick_sync`]'s rule: census maps, views.
fn quick(value: Option<&str>, default: bool) -> [bool; 2] {
    match value {
        Some("maps") => [true, false],
        Some("views") => [false, true],
        value => [setting(value, default); 2],
    }
}

/// Whether a compute group of one console wave that shares LDS in a way
/// barriers at its common blocks cannot order by themselves gets the finer
/// order of `victory_shader::emit::lower::lds_order`
/// (`victory_shader::emit::Options::lds_order`; `notes/cross-half-programs.md`,
/// "Shared LDS"), in every program: only with `VICTORY_HALVES_LDS_ORDER=1`.
/// Exact where it applies; a program it cannot order stays refused, or runs
/// unsynced with `VICTORY_HALVES_SHARED_LDS=1`. A list of shader hashes
/// instead of `1` turns it on for those programs only ([`lds_order_for`]).
pub(crate) fn lds_order() -> bool {
    lds_order_rule().0
}

/// Whether the program the title's 16 digits `hash` name gets that order: with
/// `VICTORY_HALVES_LDS_ORDER=1`, or when the variable lists it (as `shader
/// translated` lines print it; several with commas), so that the others keep
/// their translations and pay for no barriers. Asked by the title's pipelines
/// (`crate::pipeline::Shader`) and the warm-up (`crate::warm_shader`), and not
/// by `shader_cache`: that file's text is part of every translation's key.
///
/// The list to test, from WinMac 98853f52 (there on by default: "the
/// brightness grid had random wrong values"): `fd46520032208bed`
/// (`CS_ComputeLuminanceBilateralGrid`), `9809b8d965b04935`,
/// `a2f1004f8d6d7aad` and `bdf438d5731d36cc` (`CS_MinMax_*_Parallel`).
pub(crate) fn lds_order_for(hash: &str) -> bool {
    let (all, only) = lds_order_rule();
    *all || only.iter().any(|h| h == hash)
}

fn lds_order_rule() -> &'static (bool, Vec<String>) {
    static RULE: OnceLock<(bool, Vec<String>)> = OnceLock::new();
    RULE.get_or_init(|| {
        let value = std::env::var("VICTORY_HALVES_LDS_ORDER").unwrap_or_default();
        match lds_order_of(&value) {
            Ok(rule) => {
                if rule.0 {
                    tracing::info!(
                        "VICTORY_HALVES_LDS_ORDER=1: one-wave64 groups that share LDS get group barriers where every lane runs, when that orders the LDS exactly"
                    );
                } else if !rule.1.is_empty() {
                    tracing::info!(
                        programs = ?rule.1,
                        "VICTORY_HALVES_LDS_ORDER: one-wave64 groups that share LDS get group barriers where every lane runs, when that orders the LDS exactly, in these programs only"
                    );
                }
                rule
            }
            Err(bad) => {
                tracing::warn!(bad, "VICTORY_HALVES_LDS_ORDER: neither 0, 1 nor a list of 16-digit hashes; no program gets the order");
                (false, Vec::new())
            }
        }
    })
}

/// `VICTORY_HALVES_LDS_ORDER`'s rule: every program (`1`), or those listed
/// (none: unset, empty or `0`), or the first part that is no hash.
fn lds_order_of(value: &str) -> Result<(bool, Vec<String>), String> {
    match value.trim() {
        "1" => Ok((true, Vec::new())),
        "0" => Ok((false, Vec::new())),
        list => nobounds(list).map(|only| (false, only)),
    }
}

/// Whether a lane read across the two 32-lane halves of a console wave64,
/// in a block every lane runs once, is handed over through group-shared
/// memory at a group barrier (`victory_shader::emit::lower::exchange`,
/// `victory_shader::emit::Options::halves_exchange`;
/// `notes/ray-tracing-plan.md`): only with `VICTORY_HALVES_EXCHANGE=1`.
/// Exact where it applies; a read it does not cover stays refused, or is
/// answered by the reader's half with `VICTORY_HALVES_LOCAL=1`.
pub(crate) fn exchange() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_HALVES_EXCHANGE").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_HALVES_EXCHANGE=1: lane reads across 32-lane halves are handed over through group-shared memory where every lane runs"
            );
        }
        on
    })
}

/// Whether, in a program in halves with half-local reads
/// (`VICTORY_HALVES_LOCAL=1`), a read across the halves is handed over the
/// way VIctory-macOS does it (its #309, #360 and #376;
/// `victory_shader::emit::Options::halves_across`) before it is answered
/// from the reader's own half: only with `VICTORY_HALVES_ACROSS=1`. This
/// line's own exchange (`VICTORY_HALVES_EXCHANGE=1`) still comes first.
/// Unset, a translation with half-local reads is what it was before that
/// hand-over was merged; without half-local reads the hand-over is always
/// made, as in VIctory-macOS, where the read would otherwise be refused.
pub(crate) fn across() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_HALVES_ACROSS").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_HALVES_ACROSS=1: reads across 32-lane halves are handed over as in VIctory-macOS where every lane of the group runs together, before half-local reads answer them"
            );
        }
        on
    })
}

/// Whether a compute group of one console wave that shares LDS across the
/// rounds of a loop, with lanes that leave the program before it, gets
/// group barriers where every thread that has not ended meets
/// (`victory_shader::emit::lower::lds_rounds`,
/// `victory_shader::emit::Options::lds_rounds`; `notes/replay-determinism.md`,
/// "HairOnly, 27 November"): only with `VICTORY_HALVES_LDS_ROUNDS=1`. The
/// title's hair shadow masks (`0a5ecfee6b79e13b`) then no longer race
/// between the halves. Exact for the LDS where it applies; a program it
/// does not order stays as it was (refused, or raced with
/// `VICTORY_HALVES_SHARED_LDS=1`). It rests on a thread that has ended not
/// holding up a group barrier, measured on D3DMetal.
pub(crate) fn lds_rounds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_HALVES_LDS_ROUNDS").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_HALVES_LDS_ROUNDS=1: one-wave64 groups that share LDS across loop rounds get group barriers where every thread that has not ended meets, when that orders the LDS exactly"
            );
        }
        on
    })
}

/// Hand port of trustno1-coder/VIctory-NVIDIA #2421 (steven-seagull27,
/// 8be4a73f): whether a wave64 compute program of more than 32 threads that
/// loads a UAV after a UAV store with no group barrier between gets group
/// barriers where every lane of the group runs together
/// (`victory_shader::emit::Options::halves_order`): only with
/// `VICTORY_HALVES_ORDER=1`. The console wave's lockstep orders such a load
/// after another lane's store; two 32-lane host waves do not. The programs
/// that have it are logged at translation either way ("UAV order across
/// 32-lane halves").
pub(crate) fn halves_order() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_HALVES_ORDER").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_HALVES_ORDER=1: wave64 compute programs that load a UAV after another lane's store get group barriers where every lane runs together"
            );
        }
        on
    })
}

/// After notmytempo's `FAST_MATH` (ryriiiigh, `fork/victory-shader-speed.patch`):
/// whether the float lowering leaves out what a known operand makes
/// unnecessary (`victory_shader::emit::Options::fast_math`): the signed-zero
/// fix-up of a minimum or maximum of one value twice or with a constant that
/// is no zero, the flush of the other operand where that constant beats every
/// denormal, and the zero tests of a legacy multiply with a constant, of a
/// square, or of a positive constant times a value converted from an integer.
/// Only with `VICTORY_FAST_MATH=1`. The same results, bit for bit.
pub(crate) fn fast_math() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_FAST_MATH").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_FAST_MATH=1: minimum, maximum and legacy multiply leave out the fix-ups a known operand makes unnecessary"
            );
        }
        on
    })
}

/// mac (`VICTORY_GPU=metal`, `crate::metal::rt_usage`): single-sample
/// colour render targets of resources without unordered access are made
/// without `MTLTextureUsageShaderWrite` and `MTLTextureUsagePixelFormatView`,
/// so Apple GPUs compress them losslessly, and promoted (copied into one
/// made with both) at the first use that needs either. Only with
/// `VICTORY_METAL_RT_LAZY_USAGE=1`, until measured.
pub(crate) fn rt_lazy_usage() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_METAL_RT_LAZY_USAGE").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_METAL_RT_LAZY_USAGE=1: single-sample colour render targets are made without shader write and pixel format views (lossless compression on Apple GPUs) and promoted to a copy with both at the first use that needs either"
            );
        }
        on
    })
}

/// `VICTORY_LEGACY_MUL=plain` (a measurement, off by default): legacy
/// multiplies are translated as plain products, without the zero tests
/// (`victory_shader::emit::Options::plain_legacy_mul`). Not exact: zero
/// times infinity or NaN gives NaN instead of 0.
pub(crate) fn plain_legacy_mul() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_LEGACY_MUL").is_ok_and(|v| v.trim() == "plain");
        if on {
            tracing::warn!("VICTORY_LEGACY_MUL=plain: legacy multiplies are plain products (a measurement; not exact)");
        }
        on
    })
}

/// `VICTORY_FLOAT_EMU` (off by default; a measurement, not exact): the
/// console float rules left out of translations
/// (`victory_shader::emit::Options::plain_float`): `ftz` denormal flushes,
/// `minmax` the signed-zero fix-ups of min and max, `trig` the turn
/// reduction of sine and cosine, comma-separated, or `plain` for all three.
pub(crate) fn plain_float() -> u8 {
    static BITS: OnceLock<u8> = OnceLock::new();
    *BITS.get_or_init(|| {
        let value = std::env::var("VICTORY_FLOAT_EMU").unwrap_or_default();
        let mut bits = 0u8;
        for part in value.split(',').map(str::trim) {
            bits |= match part {
                "plain" => 7,
                "ftz" => 1,
                "minmax" => 2,
                "trig" => 4,
                _ => 0,
            };
        }
        if bits != 0 {
            tracing::warn!(bits, "VICTORY_FLOAT_EMU: console float rules left out of translations (1 ftz, 2 minmax, 4 trig; a measurement, not exact)");
        }
        bits
    })
}

/// `VICTORY_LEGACY_MUL=min` (off by default): a legacy multiply's zero
/// tests as one float compare, `min(|a|, |b|) < 2^-126`
/// (`victory_shader::emit::Options::min_legacy_mul`). The same results.
pub(crate) fn min_legacy_mul() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_LEGACY_MUL").is_ok_and(|v| v.trim() == "min");
        if on {
            tracing::info!("VICTORY_LEGACY_MUL=min: legacy multiplies test their zeros as min(|a|, |b|) < 2^-126");
        }
        on
    })
}

/// After notmytempo's `FAST_EXCHANGE` (ryriiiigh, `fork/victory-shader-speed.patch`,
/// the fused pair exchange): whether, with `VICTORY_HALVES_WHOLE_WAVE=1`, a
/// first-lane read under a narrowed EXEC is handed over across the 32-lane
/// halves at one group barrier, each half's ballot and its own first lane's
/// value together, instead of two (`victory_shader::emit::Options::halves_fast_first`).
/// Only with `VICTORY_HALVES_FAST_FIRST=1`. The same value.
pub(crate) fn fast_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_HALVES_FAST_FIRST").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_HALVES_FAST_FIRST=1: a first-lane read under a narrowed EXEC is handed over across the halves at one barrier"
            );
        }
        on
    })
}

/// Whether a compute program run in 32-lane halves is asked for in its exact
/// form before `VICTORY_HALVES_LOCAL` and `VICTORY_HALVES_SHARED_LDS` make it
/// approximate (`victory_shader::emit::Options::halves_exact_first`). Only
/// with `VICTORY_HALVES_EXACT_FIRST=1`.
pub(crate) fn exact_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_HALVES_EXACT_FIRST").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_HALVES_EXACT_FIRST=1: programs in halves are approximated only where they have no exact form"
            );
        }
        on
    })
}

/// From the macbox-gdk fork (a7b3583, "per-site lockstep slots"): the
/// programs in which a group-lockstep branch in a block on no cycle hands its
/// decision over through slots of its own, with no group barrier after its
/// loads (`victory_shader::emit::Options::halves_site_slots`). The same
/// values. `VICTORY_HALVES_SITE_SLOTS` (off by default; C7 of the 17 December
/// plan): `1` the two of the sun shadows' gather that cost the most, `all`, or
/// a list of hashes.
fn site_slots_programs() -> Option<&'static Programs> {
    static ASKED: OnceLock<Option<Programs>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            let own = ["922e1d0ee1e19a85", "be6ce5d849d51127"];
            Programs::read("VICTORY_HALVES_SITE_SLOTS", &own, "in these compute programs a lockstep branch outside a loop has slots of its own and no barrier after its loads")
        })
        .as_ref()
}

pub(crate) fn site_slots() -> bool {
    site_slots_programs().is_some()
}

/// By default lane pairs stay off. The two compute programs named by
/// VICTORY_LANE_PAIRS=1 are the two shadow gathers with per-site slots.
fn lane_pairs_programs() -> Option<&'static Programs> {
    static ASKED: OnceLock<Option<Programs>> = OnceLock::new();
    ASKED.get_or_init(|| Programs::read(
        "VICTORY_LANE_PAIRS",
        &["922e1d0ee1e19a85", "be6ce5d849d51127"],
        "these compute programs run with two console lanes to a thread",
    )).as_ref()
}

pub(crate) fn lane_pairs() -> bool {
    lane_pairs_programs().is_some()
}

/// [`lane_pairs_programs`] of the program named by `hash`.
pub(crate) fn lane_pairs_for(hash: &str) -> bool {
    lane_pairs_programs().is_some_and(|p| p.take(hash))
}

/// Says of a program the switch takes, when it is translated, whether it runs
/// in lane pairs now or why it keeps the form it had.
pub(crate) fn lane_pairs_made(container: &[u8], made: Option<Result<(), &'static str>>) {
    let hash = &blake3::hash(container).to_hex()[..16];
    match made {
        Some(Ok(())) => tracing::info!(hash, "VICTORY_LANE_PAIRS: translated with two console lanes to a thread"),
        // (With `all`, every program that is not of 64-lane waves is one.)
        Some(Err(why)) if !matches!(lane_pairs_programs(), Some(Programs::All)) => {
            tracing::warn!(hash, why, "VICTORY_LANE_PAIRS: not made, it keeps the form it had");
        }
        _ => {}
    }
}

/// The compute programs of the sun's shadows whose skipped regions move
/// scalars through other registers and put them back
/// (`victory_shader::emit::Options::halves_walk_copies`).
const WALK_COPIES: [&str; 4] = ["20b78ee12ecdb57d", "ce79e9eba7ae0348", "f133e35efed2a48a", "fa0bd10a35bfef3c"];

/// From WinMac (a8574df, TeamConceptKR; GPL-3.0): the compute programs in
/// which the halves' walk sees through copies of scalars.
/// `VICTORY_HALVES_WALK_COPIES` (all by default as on SebMac; needs
/// `VICTORY_HALVES_WALK=1`): `1` [`WALK_COPIES`], `all`, or a list of hashes.
fn walk_copies_programs() -> Option<&'static Programs> {
    static ASKED: OnceLock<Option<Programs>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            // SebMac already proved ordinary SGPR copies and spills, with
            // independent checks of writes that can escape a skipped region.
            if std::env::var_os("VICTORY_HALVES_WALK_COPIES").is_none() {
                return Some(Programs::All);
            }
            Programs::read(
                "VICTORY_HALVES_WALK_COPIES",
                &WALK_COPIES,
                "in these compute programs a skipped region that only moves scalars about and puts them back is opened to every lane (dark stripes in the sun's shadows)",
            )
        })
        .as_ref()
}

/// [`walk_copies_programs`] of the program named by `hash`.
pub(crate) fn walk_copies_for(hash: &str) -> bool {
    walk_copies_programs().is_some_and(|p| p.take(hash))
}

/// Says of a program the switch takes, when it is translated, whether that
/// changed it (`victory_shader::emit::walk_copies_used`): with `false` it was
/// refused all the same and is what it is without the switch.
pub(crate) fn walk_copies_made(container: &[u8], changed: bool) {
    let hash = &blake3::hash(container).to_hex()[..16];
    if changed || WALK_COPIES.contains(&hash) {
        tracing::info!(hash, changed, "VICTORY_HALVES_WALK_COPIES: translated");
    }
}

/// Says, when the title makes a pipeline of one of [`WALK_COPIES`], whether
/// the switch took it, and which translation it got (the hash of its DXIL), so
/// that one from the cache can be told from the one without the switch too.
/// Whether the title then runs it is not known here.
pub(crate) fn walk_copies_met(hash: &str, cached: bool, dxil: &[u8]) {
    if WALK_COPIES.contains(&hash) {
        let asked = walk() && walk_copies_programs().is_some_and(|p| p.take(hash));
        let dxil = &blake3::hash(dxil).to_hex()[..16];
        tracing::info!(hash, asked, cached, dxil, "VICTORY_HALVES_WALK_COPIES: a program of the sun's shadows is made");
    }
}

/// Whether the console's flush of 32-bit denormals is left out where the
/// value cannot be one (`victory_shader::emit::Options::fast_flush`): the
/// result of a minimum, maximum or median, after an output modifier, a
/// flushed value clamped, a converted integer, a constant. Only with
/// `VICTORY_FAST_FLUSH=1`. The same results, bit for bit.
pub(crate) fn fast_flush() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_FAST_FLUSH").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_FAST_FLUSH=1: values that cannot be denormals are not flushed again"
            );
        }
        on
    })
}

/// From the macbox-gdk fork (97e8ef7, where it is part of its fast flush):
/// whether translations rest on the host reading 32-bit denormals as zeros
/// in float compares, minimums, maximums and arithmetic, and on its
/// arithmetic giving none (`victory_shader::emit::Options::host_daz`), as
/// Apple GPUs do (measured on an M1 Max, `docs/macos.md`): the console's
/// flush is then a compare with zero, a minimum or maximum flushes its
/// result once instead of both operands, and sums and products are not
/// flushed again. Only with `VICTORY_HOST_DAZ=1`, until measured in the
/// game. The same results on such a host only, so never on by itself.
pub(crate) fn host_daz() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = host_daz_rule(std::env::var("VICTORY_HOST_DAZ").ok().as_deref());
        if on {
            tracing::info!(
                "VICTORY_HOST_DAZ=1: translations rest on the host reading denormals as zeros (Apple GPUs): the flush is a compare with zero, a minimum or maximum flushes once, sums and products are not flushed again"
            );
        }
        on
    })
}

/// `VICTORY_HOST_DAZ`'s rule: on only for `1`.
fn host_daz_rule(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

#[cfg(test)]
mod host_daz_tests {
    use super::host_daz_rule;

    #[test]
    fn the_host_denormal_switch_is_off_unless_it_is_1() {
        for off in [None, Some(""), Some("0"), Some("yes"), Some("true"), Some("2")] {
            assert!(!host_daz_rule(off), "{off:?}");
        }
        assert!(host_daz_rule(Some("1")) && host_daz_rule(Some(" 1 ")));
        // Read once; the tests never set it.
        if std::env::var_os("VICTORY_HOST_DAZ").is_none() {
            assert!(!super::host_daz());
        }
    }
}

/// From the macbox-gdk fork (a7b3583, where it is part of its fast math):
/// whether a minimum, maximum or median that only float arithmetic and float
/// compares read is the host's own operation, one instruction for a minimum
/// or maximum, two for one of three and four for a median
/// (`victory_shader::emit::Options::fast_minmax`). Only with
/// `VICTORY_FAST_MINMAX=1`, and it acts only with `VICTORY_HOST_DAZ=1`, whose
/// host reads the denormal such an operation may give as the zero the
/// console's gives; `VICTORY_FAST_MATH` is not needed. Not exact: the sign
/// of a zero result, and a median with a NaN among its operands, may differ.
pub(crate) fn fast_minmax() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = fast_minmax_rule(std::env::var("VICTORY_FAST_MINMAX").ok().as_deref());
        if on && host_daz() {
            tracing::info!(
                "VICTORY_FAST_MINMAX=1: a minimum, maximum or median only float arithmetic reads is the host's own operation (not exact: a zero's sign, a median of a NaN)"
            );
        } else if on {
            tracing::warn!(
                "VICTORY_FAST_MINMAX=1 changes nothing without VICTORY_HOST_DAZ=1 (it rests on the host reading denormals as zeros)"
            );
        }
        on
    })
}

/// mac: [`fast_minmax`]'s medians of a NaN, and the zeros a reciprocal, a
/// root or a logarithm reads, are the console's
/// (`victory_shader::emit::Options::med3_nan`). Only with
/// `VICTORY_MED3_NAN=1` (B3 and B5 of the 17 December bundle).
pub(crate) fn med3_nan() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_MED3_NAN").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_MED3_NAN=1: a median of a NaN is the least of the others, and a zero keeps its sign before a reciprocal (with VICTORY_FAST_MINMAX=1)");
        }
        on
    })
}

/// mac: a gather at a level gives 0 for a texel outside the level without
/// reading there (`victory_shader::emit::Options::gather_clamp`). Only with
/// `VICTORY_GATHER_CLAMP=1` (A2 of the 17 December bundle).
pub(crate) fn gather_clamp() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_GATHER_CLAMP").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_GATHER_CLAMP=1: gathers at a level read no texel outside it");
        }
        on
    })
}

/// mac: the programs (the title's hashes) that keep exact reciprocals with
/// `VICTORY_RCP_FAST=1`: compiled with the host's own they take more spill
/// memory. Made 17 Dec 2026 on an M1 Max from every compute and pixel program
/// at hand, translated with the owner's switches both ways
/// (`shader_cache`'s `dump_both_ways`) and compiled with the converter's flags
/// 0x487 (four shadow programs 0x486, as `VICTORY_METAL_NOBOUNDS` runs them):
/// the spill bytes of the compiled code's metadata (its field 14, not the
/// registers, field 0), larger by any amount, and those not compared. One a
/// line, in order.
const RCP_EXACT: &str = include_str!("metal/rcp_exact.txt");
/// And two that spill less with them without bounds checks, and more with.
const RCP_EXACT_CHECKED: [&str; 2] = ["922e1d0ee1e19a85", "be6ce5d849d51127"];

/// Whether this program keeps exact reciprocals with the switch on.
pub(crate) fn rcp_exact_for(hash: &str) -> bool {
    rcp_fast() && rcp_exact(hash)
}

fn rcp_exact(hash: &str) -> bool {
    static LIST: OnceLock<Vec<&str>> = OnceLock::new();
    LIST.get_or_init(|| RCP_EXACT.lines().collect()).binary_search(&hash).is_ok() || (RCP_EXACT_CHECKED.contains(&hash) && !nobounds_hash(hash))
}

/// The compute programs `VICTORY_FLOAT_CONTRACT=1` takes: of the sixteen
/// costly ones compiled both ways on an M1 Max on 23 December 2026 (every
/// sum and product marked, through the command-line converter), those whose
/// code became smaller by 1 % or more and which spill no more registers to
/// memory: the sun's shadow gather (-3.9 %, spill 256 to 208 bytes), a light
/// gather (-1.1 %, none) and a small one (-1.7 %, none).
const CONTRACT: [&str; 3] = ["922e1d0ee1e19a85", "c7feccae4e01e454", "3811b0734e389cd6"];

/// mac: `VICTORY_FLOAT_CONTRACT` (off by default, not measured in the game):
/// in these compute programs the host may make one operation of a product and
/// the sum that takes it (`victory_shader::emit::Options::contract`): the last
/// bits differ. `1` [`CONTRACT`], `all`, or a list of hashes.
fn contract_programs() -> Option<&'static Programs> {
    static ASKED: OnceLock<Option<Programs>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            Programs::read(
                "VICTORY_FLOAT_CONTRACT",
                &CONTRACT,
                "in these compute programs the host may fuse a product and the sum that takes it (the last bits differ)",
            )
        })
        .as_ref()
}

/// [`contract_programs`] of the program named by `hash`.
pub(crate) fn contract_for(hash: &str) -> bool {
    contract_programs().is_some_and(|p| p.take(hash))
}

/// The compute programs `VICTORY_FLOAT_LOOSE=1` takes: a light gather whose
/// code became 4.3 % smaller with these flags and 1.1 % with `contract` alone
/// (M1 Max, 23 December 2026, every sum and product marked).
const LOOSE: [&str; 1] = ["c7feccae4e01e454"];

/// mac: `VICTORY_FLOAT_LOOSE` (off by default, not measured in the game): in
/// these compute programs the host may do what `VICTORY_FLOAT_CONTRACT` lets
/// it, and give a zero of the other sign (`victory_shader::emit::Options::
/// loose`). `1` [`LOOSE`], `all`, or a list of hashes.
fn loose_programs() -> Option<&'static Programs> {
    static ASKED: OnceLock<Option<Programs>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            Programs::read(
                "VICTORY_FLOAT_LOOSE",
                &LOOSE,
                "in these compute programs the host may fuse a product and its sum and give a zero of the other sign (the last bits differ)",
            )
        })
        .as_ref()
}

/// [`loose_programs`] of the program named by `hash`.
pub(crate) fn loose_for(hash: &str) -> bool {
    loose_programs().is_some_and(|p| p.take(hash))
}

/// mac: which compute programs read the constants of their loops once a
/// thread group (`victory_shader::emit::Options::loop_constants`):
/// `VICTORY_LOOP_CONSTANTS=1` every one the rule takes, or a list of the
/// title's hashes (16 digits, commas). Off by default, until measured.
fn loop_constants_list() -> &'static Option<Vec<String>> {
    static LIST: OnceLock<Option<Vec<String>>> = OnceLock::new();
    LIST.get_or_init(|| {
        let list = loop_constants_rule(std::env::var("VICTORY_LOOP_CONSTANTS").ok().as_deref());
        match &list {
            Some(l) if l.is_empty() => tracing::info!("VICTORY_LOOP_CONSTANTS=1: constants read in a compute program's loops are read once a thread group"),
            Some(l) => tracing::info!(programs = l.len(), "VICTORY_LOOP_CONSTANTS: the listed programs read the constants of their loops once a thread group"),
            None => {}
        }
        list
    })
}

/// `VICTORY_LOOP_CONSTANTS`'s rule: `None` off, an empty list every program.
fn loop_constants_rule(value: Option<&str>) -> Option<Vec<String>> {
    match value.map(str::trim) {
        None | Some("" | "0") => None,
        Some("1") => Some(Vec::new()),
        Some(list) => {
            let hashes: Vec<String> = list.split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect();
            let good = |h: &String| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit());
            if hashes.iter().all(good) {
                return Some(hashes);
            }
            tracing::warn!(list, "VICTORY_LOOP_CONSTANTS is neither 0, 1 nor a list of 16-digit hashes: off");
            None
        }
    }
}

pub(crate) fn loop_constants() -> bool {
    loop_constants_list().is_some()
}

/// mac: what compute programs are translated a second time with, for the
/// halves of one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Second {
    Rcp = 1,
    Loops = 2,
    NoFence = 3,
    Slots = 4,
    /// Built without bounds checks, its writes guarded ([`nobounds_all`]).
    Bounds = 5,
}

impl Second {
    /// Whether a program `VICTORY_METAL_NOBOUNDS` lists is made the second way
    /// too (both ways without bounds checks).
    pub(crate) fn with_nobounds(self) -> bool {
        matches!(self, Second::NoFence | Second::Slots | Second::Bounds)
    }
}

/// The compute programs a switch takes.
#[derive(Debug, PartialEq, Eq)]
enum Programs {
    All,
    These(Vec<String>),
}

impl Programs {
    /// `value` as a switch over programs has it: unset, empty or `0` none
    /// (`None`), `1` those of `own`, `all` every one, else a list of the
    /// title's hashes (16 digits, commas); anything else none, as an error.
    fn of(value: Option<&str>, own: &[&str]) -> Result<Option<Programs>, String> {
        match value.map(str::trim) {
            None | Some("" | "0") => Ok(None),
            Some("1") => Ok(Some(Programs::These(own.iter().map(|h| (*h).to_owned()).collect()))),
            Some(all) if all.eq_ignore_ascii_case("all") => Ok(Some(Programs::All)),
            Some(list) => {
                let hashes: Vec<String> = list.split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect();
                let good = |h: &String| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit());
                if hashes.iter().all(good) { Ok(Some(Programs::These(hashes))) } else { Err(list.to_owned()) }
            }
        }
    }

    fn take(&self, hash: &str) -> bool {
        match self {
            Programs::All => true,
            Programs::These(l) => l.iter().any(|h| h == hash),
        }
    }

    /// The programs of switch `name`, read and said (`what` it does) once.
    fn read(name: &'static str, own: &[&str], what: &str) -> Option<Programs> {
        match Programs::of(std::env::var(name).ok().as_deref(), own) {
            Ok(None) => None,
            Ok(Some(p)) => {
                let programs = match &p {
                    Programs::All => "every one".to_owned(),
                    Programs::These(l) => l.len().to_string(),
                };
                tracing::info!(programs, "{name}: {what}");
                Some(p)
            }
            Err(list) => {
                tracing::warn!(list, "{name} is neither 0, 1, all nor a list of 16-digit hashes: off");
                None
            }
        }
    }
}

/// The programs `VICTORY_NOFENCE=1` takes: the volumetric light's 32 gathers.
/// Compiled both ways on an M1 Max (17 December) every one of them spills
/// less, 9744 bytes in all to 4896. Not the 32 of the ray-marched local
/// lights: they read one of their textures again after they wrote it, so that
/// a fence stays, and 8 of them spill 16 bytes more. One a line, in order.
const LIGHT_VOLUME: &str = include_str!("metal/light_volume.txt");

/// mac: `VICTORY_NOFENCE` (off by default; N1 of the 17 December plan): the
/// compute programs whose reads of a texture they write, before they write
/// any, go through a read-only view, for which the converter puts no fence
/// (`victory_shader::emit::Options::own_reads`): `1` those of the volumetric
/// light ([`LIGHT_VOLUME`]), `all`, or a list of hashes. From the fence-free
/// programs made by hand on 13 December (the same texels).
fn nofence_programs() -> Option<&'static Programs> {
    static ASKED: OnceLock<Option<Programs>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            let own: Vec<&str> = LIGHT_VOLUME.lines().collect();
            Programs::read("VICTORY_NOFENCE", &own, "these compute programs read the textures they write through read-only views, before they write any")
        })
        .as_ref()
}

pub(crate) fn nofence() -> bool {
    nofence_programs().is_some()
}

/// What became of a compute program in a run whose halves differ by a
/// translation switch, counted in the bridge's "ab" line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SecondMade {
    /// The switch changes nothing in it.
    Alike = 0,
    /// It could not be made the second way: alike in both halves.
    Failed = 1,
    /// `VICTORY_METAL_NOBOUNDS` lists it: alike in both halves.
    NoBounds = 2,
    /// The switch's list leaves it out.
    NotAsked = 3,
}

/// Whether switch `which` is asked for program `hash`, by its list.
pub(crate) fn second_asked(which: Second, hash: &str) -> bool {
    match which {
        Second::Rcp => !rcp_exact(hash),
        Second::Loops => loop_constants_list().as_ref().is_some_and(|l| l.is_empty() || l.iter().any(|h| h == hash)),
        Second::NoFence => nofence_programs().is_some_and(|p| p.take(hash)),
        Second::Slots => site_slots_programs().is_some_and(|p| p.take(hash)),
        Second::Bounds => nobounds_all_takes(hash),
    }
}

/// mac: `VICTORY_METAL_AB=rcp` with `VICTORY_RCP_FAST=1`, or `=loops` with
/// `VICTORY_LOOP_CONSTANTS`: programs are translated without that switch, and
/// the compute programs it changes a second time with it; the bridge runs
/// the second pipelines in every other window of the run. (Graphics programs
/// are without it in both.) And so `=nofence` with `VICTORY_NOFENCE`, `=slots`
/// with `VICTORY_HALVES_SITE_SLOTS`, `=bounds_all` with [`nobounds_all`], in
/// every other 64 presents.
pub(crate) fn ab_second() -> Option<Second> {
    static SECOND: OnceLock<Option<Second>> = OnceLock::new();
    *SECOND.get_or_init(|| match std::env::var("VICTORY_METAL_AB").ok().as_deref().map(str::trim) {
        Some("rcp") if rcp_fast() => Some(Second::Rcp),
        Some("loops") if loop_constants() => Some(Second::Loops),
        Some("nofence") if nofence() => Some(Second::NoFence),
        Some("slots") if site_slots() => Some(Second::Slots),
        Some("bounds_all") if nobounds_all() => Some(Second::Bounds),
        Some(ab @ ("rcp" | "loops" | "nofence" | "slots")) => {
            tracing::warn!(ab, "VICTORY_METAL_AB does nothing: its switch (VICTORY_RCP_FAST=1, VICTORY_LOOP_CONSTANTS, VICTORY_NOFENCE, VICTORY_HALVES_SITE_SLOTS) is off");
            None
        }
        _ => None,
    })
}

/// mac: `VICTORY_METAL_RECT_VERTEX=1` (off by default; G1 of the 17 December
/// plan): rectangle lists whose vertex program allows it (the tiled lighting's
/// and weathering's) are drawn as triangle lists by a vertex program that
/// completes each rectangle itself, not through a mesh program behind it. An
/// indirect mesh draw after compute work costs an M1 Max a gap before its
/// pass, with or without a rectangle in it (g1bench.m: three passes of 85
/// draws 3.53 ms, as vertex draws 0.36). With `VICTORY_METAL_AB=rects`, in the
/// lists recorded in every other 64 frames.
pub(crate) fn rect_vertex() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_METAL_RECT_VERTEX").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_METAL_RECT_VERTEX=1: rectangle lists are completed by their vertex programs and drawn as triangles");
        }
        on
    })
}

/// mac: the title's reciprocals may use the host's own
/// (`victory_shader::emit::Options::rcp_fast`). Only with
/// `VICTORY_RCP_FAST=1`, until measured.
pub(crate) fn rcp_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_RCP_FAST").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_RCP_FAST=1: v_rcp_f32 divides with the reciprocal allowed (arcp), not exactly");
        }
        on
    })
}

/// mac: a number a compute program compares with one constant after another
/// is looked up in a table (`victory_shader::emit::Options::number_chains`).
/// Only with `VICTORY_NUMBER_CHAINS=1`, until measured.
pub(crate) fn number_chains() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_NUMBER_CHAINS").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_NUMBER_CHAINS=1: compute programs look a number up in a table where they compared it with eight constants or more, one after another");
        }
        on
    })
}

/// mac: in a loop over lamps each lane takes the next of its own, not the
/// wave's (`victory_shader::emit::Options::own_lamps`). Only with
/// `VICTORY_OWN_LAMPS=1`, until measured.
pub(crate) fn own_lamps() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_OWN_LAMPS").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_OWN_LAMPS=1: in a loop over the wave's lamps each lane takes the next of its own");
        }
        on
    })
}

/// mac: a value chosen by several conditions is taken where a branch said one
/// of them holds (`victory_shader::emit::Options::guard_chains`). Only with
/// `VICTORY_GUARD_CHAINS=1`, until measured.
pub(crate) fn guard_chains() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_GUARD_CHAINS").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_GUARD_CHAINS=1: guards that a branch on all their conditions settled are left out");
        }
        on
    })
}

/// mac: the address of a dword next to one read already is that one's with bits
/// set, not a sum (`victory_shader::emit::Options::low_or`, from Florida,
/// GPL-3.0). Only with `VICTORY_LOW_OR=1`, until measured.
pub(crate) fn low_or() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_LOW_OR").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_LOW_OR=1: buffer addresses next to one another are made by setting bits, where these are known to be 0");
        }
        on
    })
}

/// mac: a typed buffer is read as integers whatever its format, without asking
/// which it has (`victory_shader::emit::Options::typed_integer`, after HybridMac
/// by bobaknabe, GPL-3.0). Only with `VICTORY_TYPED_INTEGER=1`, until measured,
/// and only on native Metal: D3D12 does not define it.
pub(crate) fn typed_integer() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !setting(std::env::var("VICTORY_TYPED_INTEGER").ok().as_deref(), false) {
            return false;
        }
        #[cfg(windows)]
        let there = crate::metal::on();
        #[cfg(not(windows))]
        let there = false;
        if there {
            tracing::info!("VICTORY_TYPED_INTEGER=1: typed buffers are read as integers whatever their format, without a branch");
        } else {
            tracing::warn!("VICTORY_TYPED_INTEGER does nothing: it needs VICTORY_GPU=metal");
        }
        there
    })
}

/// mac: what the view-stride table says of a typed buffer is read once, before
/// the first branch where that is safe
/// (`victory_shader::emit::Options::typed_fuse`, from Florida, GPL-3.0). Only
/// with `VICTORY_TYPED_FUSE=1`, until measured.
pub(crate) fn typed_fuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_TYPED_FUSE").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_TYPED_FUSE=1: the formats of typed buffers are read before a program branches, and reads that ask the same of one branch once");
        }
        on
    })
}

/// mac: a check of group memory's bounds that no thread can fail is not made
/// (`victory_shader::emit::Options::lds_bounds`, after Florida, GPL-3.0). Only
/// with `VICTORY_LDS_BOUNDS=1`, until measured.
pub(crate) fn lds_bounds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_LDS_BOUNDS").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_LDS_BOUNDS=1: checks of group memory's bounds that always hold are left out");
        }
        on
    })
}

/// The programs that pick the groups of far trees to draw (CS_Slod_Batch*):
/// BatchCull, BatchCull_ImposterOnly, BatchCullReflect, BatchNoCull,
/// BatchCull_ValidateInst and BatchCull_ValidateInstInv. The list is
/// larp-macos's (50e7f89c, GPL-3.0).
const FAR_TREES: [&str; 6] = ["1c4b3c0547e3e6fa", "651c3e09492461e5", "038bdace6570bb21", "508bd37c5156bbe2", "a80875c42562d595", "67988243e32ad516"];

/// mac: whether the program in `container` is one of [`FAR_TREES`] and
/// `VICTORY_FAR_TREES_FENCE=1` is set (off by default): the halves of its groups
/// meet before one thread closes the batch, and their meetings fence buffers
/// (`victory_shader::emit::Options::fenced_counts`).
pub(crate) fn fenced_counts_for(hash: &str) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_FAR_TREES_FENCE").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_FAR_TREES_FENCE=1: the six programs that pick the far trees' groups wait for both halves' counts");
        }
        on
    });
    on && FAR_TREES.contains(&hash)
}

/// mac: a read made before in the same block is not made again past a store to
/// group memory (`victory_shader::emit::Options::srv_gvn`, after Florida,
/// GPL-3.0). Only with `VICTORY_SRV_GVN=1`, until measured.
pub(crate) fn srv_gvn() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_SRV_GVN").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_SRV_GVN=1: a read made before is not made again past a store to group memory");
        }
        on
    })
}

/// mac: the search for the first cascade of the sun's shadow that holds a point
/// ends when it is found (`victory_shader::emit::Options::first_cascade`, the
/// idea from larp-macos, GPL-3.0). Only with `VICTORY_FIRST_CASCADE=1`, until
/// measured.
pub(crate) fn first_cascade() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_FIRST_CASCADE").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_FIRST_CASCADE=1: the search for a point's shadow cascade ends when it is found");
        }
        on
    })
}

/// mac: a logarithm or the like of where a loop's round starts is the last
/// round's of where it ended (`victory_shader::emit::Options::last_step`, the
/// idea from larp-macos, GPL-3.0). Only with `VICTORY_LAST_STEP=1`, until
/// measured.
pub(crate) fn last_step() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_LAST_STEP").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_LAST_STEP=1: a loop's round starts with what the one before worked out of its end");
        }
        on
    })
}

/// mac: a power of -1.5 is the cube of a reciprocal root
/// (`victory_shader::emit::Options::root_powers`, the idea from larp-macos,
/// GPL-3.0). The last bits differ. Only with `VICTORY_ROOT_POWERS=1`, until
/// measured.
pub(crate) fn root_powers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_ROOT_POWERS").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_ROOT_POWERS=1: a power of -1.5 is the cube of a reciprocal root");
        }
        on
    })
}

/// mac: what more the host may do with a program's own sums and products
/// (`victory_shader::emit::Options::fast_floats`): `VICTORY_DXIL_FAST_MATH=1`
/// fuse them, `full` reorder them and take NaNs and infinities for never there too (the
/// WinMac port's `DXIL_FAST_MATH`). Off by default, not measured in the game;
/// either may show as spots.
pub(crate) fn fast_floats() -> victory_shader::emit::FastFloats {
    use victory_shader::emit::FastFloats;
    static HOW: OnceLock<FastFloats> = OnceLock::new();
    *HOW.get_or_init(|| {
        let how = fast_floats_of(std::env::var("VICTORY_DXIL_FAST_MATH").ok().as_deref());
        if how != FastFloats::Off {
            tracing::warn!("VICTORY_DXIL_FAST_MATH: the host may fuse the programs' own sums and products and more ({how:?}; not exact)");
        }
        how
    })
}

fn fast_floats_of(value: Option<&str>) -> victory_shader::emit::FastFloats {
    use victory_shader::emit::FastFloats;
    match value {
        Some("1") => FastFloats::Near,
        Some("full") => FastFloats::Every,
        _ => FastFloats::Off,
    }
}

#[cfg(test)]
#[test]
fn fast_floats_are_asked_for_by_name() {
    use victory_shader::emit::FastFloats::*;
    for (value, how) in [(None, Off), (Some("0"), Off), (Some(""), Off), (Some("2"), Off), (Some("1"), Near), (Some("full"), Every)] {
        assert_eq!(fast_floats_of(value), how, "{value:?}");
    }
}

/// mac: with `VICTORY_LEGACY_MUL=plain`, zero times an infinity the program
/// made itself is 0 again (`victory_shader::emit::Options::legacy_zero`, after
/// WinMac's #653, GPL-3.0). Only with `VICTORY_LEGACY_ZERO=1`, until measured.
pub(crate) fn legacy_zero() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_LEGACY_ZERO").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_LEGACY_ZERO=1: zero times an infinity a program made itself is 0");
        }
        on
    })
}

/// mac: normalized codes read by a typed buffer load become numbers by two
/// products (`victory_shader::emit::Options::norm_products`, after the WinMac
/// port's c497761, GPL-3.0). The same bits. Only with
/// `VICTORY_NORM_PRODUCTS=1`, until measured.
pub(crate) fn norm_products() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_NORM_PRODUCTS").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_NORM_PRODUCTS=1: normalized buffer codes become numbers by two products");
        }
        on
    })
}

/// mac: the far lamps' programs read the shapes of their light from an array
/// of cubes, as the title binds it, and not from a plain 2D array
/// (`victory_shader::emit::Options::cube_arrays`, from the WinMac port's
/// 57c102c6 by Petre (kali113), GPL-3.0). Only with `VICTORY_CUBE_ARRAYS=1`:
/// it changes the picture.
pub(crate) fn cube_arrays() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_CUBE_ARRAYS").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_CUBE_ARRAYS=1: the far lamps' programs read their light's shapes as an array of cubes");
        }
        on
    })
}

/// Log only: says once of each of the far lamps' programs that the run has it
/// with `VICTORY_CUBE_ARRAYS=1`, by itself or `linked` with a mesh program.
pub(crate) fn cube_arrays_met(hash: blake3::Hash, linked: bool, from_cache: bool) {
    static MET: std::sync::Mutex<std::collections::BTreeSet<([u8; 32], bool)>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
    if MET.lock().unwrap_or_else(|e| e.into_inner()).insert((*hash.as_bytes(), linked)) {
        tracing::info!(hash = &hash.to_hex()[..16], linked, from_cache, "VICTORY_CUBE_ARRAYS: a far lamps' program reads its light's shape from an array of cubes");
    }
}

/// mac: the main shading takes its slopes as derivatives, not from reads of
/// the lanes beside (`victory_shader::emit::Options::quad_slopes`, the idea
/// from vodka-macos, GPL-3.0). Only with `VICTORY_QUAD_SLOPES=1`: it may change
/// the picture.
pub(crate) fn quad_slopes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_QUAD_SLOPES").ok().as_deref(), false);
        if on && !quad_swap() {
            tracing::warn!("VICTORY_QUAD_SLOPES=1 does nothing: it needs VICTORY_QUAD_SWAP=1");
            return false;
        }
        if on {
            tracing::info!("VICTORY_QUAD_SLOPES=1: the main shading takes its slopes as derivatives");
        }
        on
    })
}

/// Log only: says once that the run has that program with
/// `VICTORY_QUAD_SLOPES=1`, by itself or `linked` with a mesh program, and of a
/// translation made now how many slopes are derivatives (10 are to be).
pub(crate) fn quad_slopes_met(linked: bool, from_cache: bool) {
    static MET: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
    MET[usize::from(linked)].call_once(|| {
        let slopes = (!from_cache).then(victory_shader::emit::quad_slopes_made);
        tracing::info!(linked, from_cache, ?slopes, "VICTORY_QUAD_SLOPES: the main shading is here");
    });
}

/// mac: a choice the way there made already is a join
/// (`victory_shader::emit::Options::decided_selects`, after HybridMac by
/// bobaknabe, GPL-3.0). Only with `VICTORY_DECIDED_SELECTS`, until measured:
/// `1` or `all` every program, or a list of hashes.
fn decided_programs() -> Option<&'static Programs> {
    static ASKED: OnceLock<Option<Programs>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            let programs = decided_of(std::env::var("VICTORY_DECIDED_SELECTS").ok().as_deref())?;
            match &programs {
                Programs::All => tracing::info!("VICTORY_DECIDED_SELECTS=1: a choice the way there made already is a join"),
                Programs::These(l) => tracing::info!(programs = l.len(), "VICTORY_DECIDED_SELECTS: in these programs a choice the way there made already is a join"),
            }
            Some(programs)
        })
        .as_ref()
}

fn decided_of(value: Option<&str>) -> Option<Programs> {
    // (`1` was every program before there were lists.)
    let value = if value.map(str::trim) == Some("1") { Some("all") } else { value };
    Programs::of(value, &[]).unwrap_or_else(|list| {
        tracing::warn!(list, "VICTORY_DECIDED_SELECTS is neither 0, 1, all nor a list of 16-digit hashes: off");
        None
    })
}

/// [`decided_programs`] of every program, those linked with a mesh program too.
pub(crate) fn decided_selects() -> bool {
    decided_programs() == Some(&Programs::All)
}

/// [`decided_programs`] of the program the title's 16 digits `hash` name, asked
/// by the title's pipelines alone (`crate::pipeline::Shader`). (No list reaches
/// the programs linked with a mesh program, as with `VICTORY_GUARDED_WORK`, nor
/// a mesh program's compute form, nor `victory translate --cache`.)
#[cfg(windows)]
pub(crate) fn decided_selects_for(hash: &str) -> bool {
    decided_programs().is_some_and(|p| p.take(hash))
}

#[cfg(test)]
#[test]
fn decided_selects_take_the_programs_they_name() {
    let these = |l: &[&str]| Some(Programs::These(l.iter().map(|h| (*h).to_owned()).collect()));
    for value in [None, Some(""), Some("0"), Some("2"), Some("012"), Some("0123456789abcdef,x")] {
        assert_eq!(decided_of(value), None, "{value:?}");
    }
    for value in ["1", " 1 ", "all", "ALL"] {
        assert_eq!(decided_of(Some(value)), Some(Programs::All), "{value}");
    }
    let two = decided_of(Some("0123456789ABCDEF, fedcba9876543210"));
    assert_eq!(two, these(&["0123456789abcdef", "fedcba9876543210"]));
    let two = two.unwrap();
    assert!(two.take("fedcba9876543210") && !two.take("fedcba9876543211"));
}

/// mac: two barriers of a block with no memory touched between them are one
/// (`victory_shader::emit::Options::barrier_pairs`, after HybridMac by
/// bobaknabe, GPL-3.0). Only with `VICTORY_BARRIER_PAIRS=1`, until measured.
pub(crate) fn barrier_pairs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_BARRIER_PAIRS").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_BARRIER_PAIRS=1: two barriers with no memory touched between them are one");
        }
        on
    })
}

/// mac: whether a number is infinite, a NaN, finite or zero is asked of its
/// bits by one integer compare (`victory_shader::emit::Options::class_bits`).
/// Only with `VICTORY_CLASS_BITS=1`, until measured.
pub(crate) fn class_bits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_CLASS_BITS").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_CLASS_BITS=1: v_cmp_class of an infinity, a NaN, either, neither or a zero is one integer compare");
        }
        on
    })
}

/// mac: a 16-bit float the title rounds to nearest is rounded so
/// (`victory_shader::emit::Options::f16_nearest`); Apple's converter rounds
/// toward zero otherwise. Only with `VICTORY_F16_NEAREST=1` and
/// `VICTORY_F16_HOST=1`, until seen in the game.
pub(crate) fn f16_nearest() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_F16_NEAREST").ok().as_deref(), false);
        if on && f16_host() {
            tracing::info!("VICTORY_F16_NEAREST=1: a 16-bit float the program rounds to nearest even is a native narrowing");
        } else if on {
            tracing::warn!("VICTORY_F16_NEAREST=1 changes nothing without VICTORY_F16_HOST=1");
        }
        on && f16_host()
    })
}

/// The programs whose 16-bit floats overflow to an infinity with
/// `VICTORY_F16_NEAREST=1`, as on the console: read through on 26 December
/// 2026, their narrowed numbers are weights, distances, fractions and unit
/// vectors, or the title limits them itself. Any other keeps the limit of
/// 65,504 it had: an infinity in something kept from frame to frame would stay.
/// (c9da71da40af2e28 was read too, and keeps it: four of its numbers come from
/// a texture whose format is not known.)
pub(crate) const F16_UNBOUNDED: [&str; 3] = ["1cd9bc634417a981", "3b47ec04e064477f", "71883e40620a567a"];

/// Whether the program in `container` is one of [`F16_UNBOUNDED`].
pub(crate) fn f16_unbounded_for(hash: &str) -> bool {
    f16_nearest() && F16_UNBOUNDED.contains(&hash)
}

/// `VICTORY_FAST_MINMAX`'s rule: on only for `1`.
fn fast_minmax_rule(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// From vodka-macos e64c6ae (mathiash98/vodka-macos, GPL-3.0; its
/// `LARP_VIGNETTE`, `LARP_DARK_EDGES`, `LARP_DEPTH_OF_FIELD`,
/// `LARP_HEAT_HAZE`): the screen effects left out of the title's programs
/// before they are translated (`victory_shader::emit::Options::postfx`).
/// `VICTORY_POSTFX_VIGNETTE=0`, `VICTORY_POSTFX_DARK_EDGES=0`,
/// `VICTORY_POSTFX_DOF=0`, `VICTORY_POSTFX_HEAT_HAZE=0` each leave one out;
/// unset or anything else keeps the title's picture. Said once at start.
pub(crate) fn postfx() -> victory_shader::emit::Strips {
    static ASKED: OnceLock<victory_shader::emit::Strips> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let off = |name: &str| postfx_off(std::env::var(name).ok().as_deref());
        let strips = victory_shader::emit::Strips {
            vignette: off("VICTORY_POSTFX_VIGNETTE"),
            gradient: off("VICTORY_POSTFX_DARK_EDGES"),
            dof: off("VICTORY_POSTFX_DOF"),
            heat_haze: off("VICTORY_POSTFX_HEAT_HAZE"),
        };
        if strips.any() {
            tracing::info!(
                vignette = !strips.vignette,
                dark_edges = !strips.gradient,
                depth_of_field = !strips.dof,
                heat_haze = !strips.heat_haze,
                "VICTORY_POSTFX_*=0: screen effects left out of the programs that carry them, before translation (true: kept)"
            );
        }
        strips
    })
}

/// A `VICTORY_POSTFX_*` switch's rule: the effect is left out only for `0`.
fn postfx_off(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("0")
}

#[cfg(test)]
mod postfx_tests {
    #[test]
    fn an_effect_is_left_out_only_for_0() {
        assert!(super::postfx_off(Some("0")));
        assert!(super::postfx_off(Some(" 0 ")));
        for kept in [None, Some(""), Some("1"), Some("off"), Some("false")] {
            assert!(!super::postfx_off(kept), "{kept:?}");
        }
    }
}

#[cfg(test)]
mod fast_minmax_tests {
    use super::fast_minmax_rule;

    /// The programs that keep exact reciprocals are hashes in order; the two
    /// that depend on their bounds checks are not among them.
    #[test]
    fn the_programs_with_exact_reciprocals_are_a_list_in_order() {
        let list: Vec<&str> = super::RCP_EXACT.lines().collect();
        assert!(list.windows(2).all(|w| w[0] < w[1]), "in order, each once");
        assert!(list.iter().all(|h| h.len() == 16 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))));
        for h in super::RCP_EXACT_CHECKED {
            assert!(!list.contains(&h));
            assert_eq!(super::rcp_exact(h), !super::nobounds_hash(h), "{h}");
        }
        assert!(super::rcp_exact("ab5455fc6abb804f"));
        assert!(!super::rcp_exact("8bbcbda6008eaa37") && !super::rcp_exact(""));
    }

    /// The switches over programs: their own list, every one, a list given.
    #[test]
    fn a_switch_over_programs_takes_its_own_all_or_a_list() {
        use super::Programs::{self, All, These};
        let own = ["8bbcbda6008eaa37"];
        for off in [None, Some(""), Some(" 0 ")] {
            assert_eq!(Programs::of(off, &own), Ok(None), "{off:?}");
        }
        assert_eq!(Programs::of(Some("1"), &own), Ok(Some(These(vec!["8bbcbda6008eaa37".into()]))));
        assert_eq!(Programs::of(Some(" All"), &own), Ok(Some(All)));
        assert_eq!(Programs::of(Some("776D835da5ffa646,"), &own), Ok(Some(These(vec!["776d835da5ffa646".into()]))));
        for bad in ["8bbc", "yes", "776d835da5ffa646,x"] {
            assert_eq!(Programs::of(Some(bad), &own), Err(bad.to_owned()));
        }
        assert!(All.take("") && These(vec!["a".into()]).take("a") && !These(vec![]).take("a"));
        let light: Vec<&str> = super::LIGHT_VOLUME.lines().collect();
        assert!(light.len() == 32 && light.windows(2).all(|w| w[0] < w[1]) && light.iter().all(|h| h.len() == 16));
        assert!(light.contains(&"8bbcbda6008eaa37") && light.contains(&"c7feccae4e01e454"));
    }

    /// Each list takes the same 16-digit prefix as the pipeline's program
    /// name. Exercise both a hit and a miss without setting process switches.
    #[test]
    fn program_lists_agree_on_the_shader_hash() {
        use super::{Programs, loop_constants_rule, nobounds, uav_size, whole_wave_lds};
        let given = "AF1349B9F5F9A1A6";
        let list = Some(given);
        let selected = Programs::of(list, &[]).unwrap().unwrap();
        let (all, uav) = uav_size(list);
        assert!(!all);
        let filters = [loop_constants_rule(list).unwrap(), whole_wave_lds(list).unwrap(), nobounds(given).unwrap(), uav];
        for (bytes, expected) in [(b"".as_slice(), true), (b"other".as_slice(), false)] {
            let digest = blake3::hash(bytes).to_hex();
            let hash = &digest[..16];
            assert_eq!(selected.take(hash), expected);
            for only in &filters {
                assert_eq!(only.iter().any(|h| h == hash), expected);
            }
        }
    }

    #[test]
    fn loop_constants_take_every_program_or_a_list() {
        use super::loop_constants_rule as rule;
        for off in [None, Some(""), Some("0"), Some(" 0 "), Some("8bbc"), Some("8bbcbda6008eaa37,x")] {
            assert_eq!(rule(off), None, "{off:?}");
        }
        assert_eq!(rule(Some("1")), Some(vec![]));
        assert_eq!(rule(Some("8BBCBDA6008EAA37, 776d835da5ffa646,")), Some(vec!["8bbcbda6008eaa37".into(), "776d835da5ffa646".into()]));
    }

    #[test]
    fn the_fast_minimum_and_maximum_switch_is_off_unless_it_is_1() {
        for off in [None, Some(""), Some("0"), Some("yes"), Some("true"), Some("2")] {
            assert!(!fast_minmax_rule(off), "{off:?}");
        }
        assert!(fast_minmax_rule(Some("1")) && fast_minmax_rule(Some(" 1 ")));
        // Read once; the tests never set it.
        if std::env::var_os("VICTORY_FAST_MINMAX").is_none() {
            assert!(!super::fast_minmax());
        }
    }
}

/// From trustno1-coder/VIctory-NVIDIA #2389 (FIocker, 8dd30fc6): whether
/// the analysis of values one per console wave in halves leaves out three
/// lane-dependent inputs (`v_div_fmas`'s VCC, the inline sources 251-254
/// and attributes, a MAC's accumulator and `v_swap_b32`'s other side;
/// `victory_shader::emit::Options::halves_uniform_strict`): only with
/// `VICTORY_HALVES_UNIFORM_STRICT=1`. More conservative only: a first-lane
/// read of such a value is handed over across the halves, or the program
/// refused, where it was kept as the host wave's first lane before.
pub(crate) fn uniform_strict() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_HALVES_UNIFORM_STRICT").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_HALVES_UNIFORM_STRICT=1: in halves, VCC of v_div_fmas, inline sources 251-254, attributes and implicit MAC/swap reads are not one value per console wave"
            );
        }
        on
    })
}

/// Whether the halves' walk also opens regions holding whole-wave code, and
/// a first-lane read under a narrowed EXEC is handed over across the halves
/// (`victory_shader::emit::Options::halves_whole_wave`; `notes/far-ray.md`):
/// only with `VICTORY_HALVES_WHOLE_WAVE=1`, and only where
/// `VICTORY_HALVES_EXCHANGE=1` and `VICTORY_HALVES_WALK=1` are on. The
/// title's ray bin offsets (`sr_tracing:CS_GenerateRayBinOffsets`,
/// `9d1d228b02e56a96`) and shader bin offsets
/// (`shader_binning_utils:CS_GenerateShaderBinOffsets`, `8dd8d739047fe557`)
/// then count over the whole console wave instead of each half alone, and
/// one-wave groups whose LDS raced between the halves behind an early-out
/// or `if` (`sr_tracing:CS_RayBudgeting_Cull_RayBinning`, `03e3e26783a5799b`,
/// the ray pre-passes, particle emitters, reductions) get barriers instead.
/// Exact where it applies; a program it does not make exact stays as it was.
pub(crate) fn whole_wave() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_HALVES_WHOLE_WAVE").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_HALVES_WHOLE_WAVE=1: the halves' walk opens regions with whole-wave code, and first-lane reads under a narrowed EXEC are handed over, where that is exact"
            );
        }
        on
    })
}

/// Whether a skip the halves' walk would leave out is kept as a branch the
/// whole thread group takes together (`victory_shader::emit::Options::
/// halves_group_skip`; `emit::walk`, "Group skips"): only with
/// `VICTORY_HALVES_GROUP_SKIP=1`, and only where `VICTORY_HALVES_WALK=1`
/// opens skips. A group with no thread in the EXEC such a branch tests goes
/// round its region instead of walking it: the ray chain's
/// `922e1d0ee1e19a85` and `be6ce5d849d51127` walk 18 and 19 regions under
/// `VICTORY_HALVES_WHOLE_WAVE=1`. Exact where it applies (the walked
/// form's values); a program it does not apply to is walked as before.
pub(crate) fn group_skip() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_HALVES_GROUP_SKIP").ok().as_deref(), false);
        if on {
            tracing::info!(
                "VICTORY_HALVES_GROUP_SKIP=1: skips the halves' walk opens are kept as branches the whole thread group takes together"
            );
        }
        on
    })
}

/// Whether the program `container` keeps the LDS part of
/// `VICTORY_HALVES_WHOLE_WAVE=1` (the walk opening the code round unsynced
/// one-wave LDS, which barriers then order; `notes/far-ray.md`):
/// `VICTORY_HALVES_WHOLE_WAVE_LDS` unset or empty is every program (as
/// before the list came), `0` none, a comma list of 16-digit shader hashes
/// those programs only. The list to test (28 November) is the ray chain:
/// `03e3e26783a5799b` (`CS_RayBudgeting_Cull_RayBinning`) and the six
/// `CS_RayPrePass_*` (`fd8393c7f4e0e3da`, `7168dd781ca7efb9`,
/// `d2b169b82f67ec5b`, `edb8e66237fc38e6`, `049459e0c78e0d50`,
/// `11276d0c8bbe180a`): runs with the whole part showed a growing GPU cost
/// in three of five boat runs.
pub(crate) fn whole_wave_lds_for(hash: &str) -> bool {
    match whole_wave_lds_rule() {
        None => true,
        Some(only) => only.iter().any(|h| h == hash),
    }
}

fn whole_wave_lds_rule() -> &'static Option<Vec<String>> {
    static RULE: OnceLock<Option<Vec<String>>> = OnceLock::new();
    RULE.get_or_init(|| {
        let rule = whole_wave_lds(std::env::var("VICTORY_HALVES_WHOLE_WAVE_LDS").ok().as_deref());
        if let Some(only) = &rule {
            tracing::info!(
                programs = ?only,
                "VICTORY_HALVES_WHOLE_WAVE_LDS: the whole-wave walk orders one-wave LDS in these programs only"
            );
        }
        rule
    })
}

/// `VICTORY_HALVES_WHOLE_WAVE_LDS`'s rule: `None` is every program (unset,
/// empty or unreadable: today's behaviour), `Some` the programs listed
/// (`0`: none).
fn whole_wave_lds(value: Option<&str>) -> Option<Vec<String>> {
    let value = value.unwrap_or_default().trim();
    if value.is_empty() {
        return None;
    }
    if value == "0" {
        return Some(Vec::new());
    }
    let hashes: Vec<String> = value.split(',').map(|h| h.trim().to_ascii_lowercase()).collect();
    hashes
        .iter()
        .all(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(hashes)
}

/// `VICTORY_METAL_NOBOUNDS=<hash,hash,...>` (unset: none): the title's
/// compute programs, by their hash (16 digits, as `shader translated` lines
/// print it), that are also built without the converter's bounds checks
/// (its compatibility flag 1); the bridge runs that pipeline in place of the
/// checked one (with `VICTORY_METAL_AB=bounds`, in every other window).
/// Their stores to buffer views stay inside the view
/// (`victory_shader::emit::Options::store_guard`), in both pipelines; their
/// reads past a view's end are not checked any more
/// (`VICTORY_METAL_NULL_GUARD=1` gives null views memory to read). An
/// unreadable list is none. Read once; said once.
fn nobounds_list() -> &'static [String] {
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    LIST.get_or_init(|| {
        let value = std::env::var("VICTORY_METAL_NOBOUNDS").unwrap_or_default();
        match nobounds(&value) {
            Ok(list) => {
                if !list.is_empty() {
                    tracing::info!(programs = ?list, "VICTORY_METAL_NOBOUNDS: these compute programs are also built without bounds checks, their stores kept inside their views");
                }
                list
            }
            Err(bad) => {
                tracing::warn!(bad, "VICTORY_METAL_NOBOUNDS: not a list of 16-digit hashes; no program loses its bounds checks");
                Vec::new()
            }
        }
    })
}

/// `VICTORY_METAL_NOBOUNDS`'s list, each program once, or its first part
/// that is no hash.
fn nobounds(value: &str) -> Result<Vec<String>, String> {
    let mut list: Vec<String> = Vec::new();
    if value.trim().is_empty() {
        return Ok(list);
    }
    for h in value.split(',').map(|h| h.trim().to_ascii_lowercase()) {
        if h.len() != 16 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(h);
        }
        if !list.contains(&h) {
            list.push(h);
        }
    }
    Ok(list)
}

/// mac: `VICTORY_METAL_UNORM_CLEARS=1` (off by default; E3 of the 17 December
/// bundle): whole numbers cleared into a normalized texture are its channels'
/// bits, as in D3D12 (255 into R8 is 1.0), not floats of that size (which all
/// but 0 fill the channel). `crate::list::metal`'s `uint_clear_words`.
pub(crate) fn unorm_clears() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_METAL_UNORM_CLEARS").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_METAL_UNORM_CLEARS=1: whole numbers cleared into a normalized texture are its channels' bits");
        }
        on
    })
}

// ZverDVD 0.5.0 (5b33b5ca, ed0264e3, WHATS-NEW): the old 61-program list
// skipped the light cache used by the phone. These two clears reset counters
// for the entire chain and must run even with a custom list.
const COUNTER_CLEARS: [&str; 2] = ["b0dacb40e18deaeb", "da2fdff4709c3189"];
// Keep the profile identities here so a saved override can be recognized
// without reading launcher files at runtime.
// ZverDVD 0.6.5 (098a8d38) runs one more lighting dispatch. The previous
// 33-program set and all earlier sets included it in their skipped work.
const RESTORED_065: &str = "ca7946cd9fb13845";
const LIGHTING_PROFILE: &str = concat!(
    "0b66319d2ec8ee68,14264103296aa43a,1b6fe0fd2e81c2dc,27eda70a9b51b1b7,",
    "2fe078146e7045ff,321cc098721d9ca3,3506a565e0d3a428,3592426e3e9142d8,",
    "3a3c2b3f2364d207,4a1a6cda9de2974b,5a51983c7d66607b,5ed77e9e8f084dea,",
    "6200a2bc2cf0e9e8,68c2568ad0d4f2eb,715da27a0501263f,75b2d419d73bf6e6,",
    "76c35de1c2444e67,7ec32976ba4a1227,81560230fcde2b0a,8463df89f38deca1,",
    "93fb87bdc7295d2b,a119712dc08b0171,ad20c49d82b0501b,b2efa9e53e9aa087,",
    "ba8d7e9186d13c60,bf59ac28a62312e6,cf7a9d328289d2a8,cfd83392ec9ae408,",
    "dd300c5b7ad5fad2,e947e7be26d05c57,f607780aa8e502d0,fb351395fc26d2d8",
);
const RETIRED_LIGHTING: &str = concat!(
    "00e6aef268b1ef81,0a5d4f9047b3dce4,24da8a76ee9d2bda,2781ba7ca7d68e34,",
    "29cb081b31c4db70,36f04a4ed0ad1d9b,3ead96ab96fd6411,4fcf26015f70eecf,",
    "52e4d3db5aca7758,5964b734c70b91eb,5b659025dbf3781d,5ff1c28eb25904c0,",
    "655606bde02cfb00,7f29f243f0128590,a53a7977fe762268,aab1b3c7248ee5de,",
    "b58eb3ca6ee46427,b80cd30e37e3fa05,ba4e20a2fd348338,be14e72d86362031,",
    "c519f7a7946e3702,d1644714f77a1cc1,d2b169b82f67ec5b,e07a678d3f79d4cd,",
    "e127e3469993ae80,efc24eb5fd16cf7a",
);

const INTERIM_EXTRA: &str = concat!(
    "2781ba7ca7d68e34,36f04a4ed0ad1d9b,5964b734c70b91eb,5b659025dbf3781d,",
    "aab1b3c7248ee5de,b80cd30e37e3fa05,d2b169b82f67ec5b",
);

fn dispatch_skip_list(value: &str) -> Result<Vec<String>, String> {
    let mut list = nobounds(value)?;
    let before = list.len();
    // Upgrade only a complete copy of the old profile. Preserve other
    // custom entries, their order, and the caller's stored settings.
    let previous = LIGHTING_PROFILE.split(',').chain([RESTORED_065]);
    let inherited = before >= 61
        && previous
            .clone()
            .chain(RETIRED_LIGHTING.split(','))
            .chain(COUNTER_CLEARS)
            .all(|id| list.iter().any(|entry| entry == id));
    list.retain(|entry| !COUNTER_CLEARS.contains(&entry.as_str()));
    // ZverDVD 5b33b5ca skipped 40 programs. ed0264e3 restored seven for glass.
    // A copy of the older 61 may also have had either or both clears removed.
    // Compare the complete normalized 33, 40 and 59 sets. A partial match
    // (including an explicit request for the restored dispatch) stays custom.
    let exact = |extra: &'static str| {
        let mut known = previous.clone().chain(extra.split(',').filter(|id| !id.is_empty()));
        known.clone().count() == list.len() && known.all(|id| list.iter().any(|entry| entry == id))
    };
    if inherited || exact(RETIRED_LIGHTING) || exact(INTERIM_EXTRA) || exact("") {
        list.retain(|entry| entry != RESTORED_065 && !RETIRED_LIGHTING.split(',').any(|id| entry == id));
    }
    if before != list.len() {
        tracing::warn!(
            restored = before - list.len(),
            "VICTORY_METAL_SKIP_DISPATCH: restored lighting programs from an earlier profile"
        );
    }
    Ok(list)
}

/// mac: `VICTORY_METAL_SKIP_DISPATCH=<hash,...>` (unset: none; C1 of series
/// 3): the compute programs, by the title's hashes, whose dispatches the
/// bridge does not run (nor the clamp of their groups): the ray chain's, which
/// makes what we replace with our own estimate or leave out
/// (`crate::ambient_estimate_set::light_replaced`). What they wrote stays as
/// it last was; a program that reads it reads that. With `VICTORY_METAL_AB=skip` in
/// every other 64 presents. On for a whole run (no halves) they never write
/// at all, and their readers see the textures as they began: before it goes
/// to the base that is to be run so and looked at (the review of 17
/// December). Not `VICTORY_SKIP_PIPELINES`, which makes no
/// pipeline at all and cannot turn by halves. An unreadable list is none.
///
/// Where our own light does not stand in for theirs (the player's choice of
/// the light in the shade), all of them run: what they write is then what the
/// passes after them read.
#[cfg(any(windows, test))]
pub(crate) fn skip_dispatch(hash: &str) -> bool {
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        let value = std::env::var("VICTORY_METAL_SKIP_DISPATCH").unwrap_or_default();
        let list = dispatch_skip_list(&value).unwrap_or_else(|bad| {
            tracing::warn!(bad, "VICTORY_METAL_SKIP_DISPATCH: not a list of 16-digit hashes: none");
            Vec::new()
        });
        if list.is_empty() {
            return list;
        }
        if !crate::ambient_estimate_set::light_replaced() {
            tracing::info!("VICTORY_METAL_SKIP_DISPATCH: none is left out: nothing of ours stands in for their light");
            return Vec::new();
        }
        tracing::info!(programs = list.len(), "VICTORY_METAL_SKIP_DISPATCH: the dispatches of these programs are left out");
        list
    });
    list.iter().any(|h| h == hash)
}

/// mac (`VICTORY_METAL_CULL_CUT=1`): whether the title's program with this
/// hash is `CS_BatchCullBatchCSMeshlets`, which decides which meshlets of
/// moving parts (vehicles, their lamps) are skinned and drawn. It was told
/// from others by a sum over its translation, which no translation since R6
/// has had: the switch did nothing. The title's own hash stays.
pub(crate) fn meshlet_cull(hash: &str) -> bool {
    hash.starts_with("4fb416369fc50b6e")
}

/// `VICTORY_METAL_AB=tour` with `VICTORY_METAL_TOUR=<stop>,<stop>,...` (a
/// diagnostic; the bridge's `tour_stops`): the stops at which the program with
/// the title's hash `hash` is left out, one bit each (bit 1: the first stop
/// named; bit 0 is the bridge's stop with everything as it is). A stop names
/// programs by 16-digit hashes with `+` between them; other words are the
/// bridge's own.
#[cfg(any(windows, test))]
pub(crate) fn tour_stops(hash: &str) -> u64 {
    static LIST: OnceLock<Vec<(String, u64)>> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        let named = |name| std::env::var(name).unwrap_or_default();
        if named("VICTORY_METAL_AB") != "tour" {
            return Vec::new();
        }
        let list = tour_list(&named("VICTORY_METAL_TOUR"));
        tracing::info!(programs = list.len(), "VICTORY_METAL_TOUR: these programs are left out in turn");
        list
    });
    list.iter().filter(|(h, _)| h == hash).fold(0, |all, (_, stop)| all | stop)
}

/// The programs `value` names, with the bit of their stop.
#[cfg(any(windows, test))]
fn tour_list(value: &str) -> Vec<(String, u64)> {
    let mut list = Vec::new();
    for (i, stop) in value.split(',').take(7).enumerate() {
        for hash in stop.split('+').filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit())) {
            list.push((hash.to_ascii_lowercase(), 2 << i));
        }
    }
    list
}

/// mac: `VICTORY_METAL_NOBOUNDS_ALL=1` (off by default; B1 of the 17 December
/// bundle, after macbox-gdk #279, GPL-3.0): every compute program of the
/// title's is built without the converter's bounds checks, but those
/// `VICTORY_METAL_BOUNDS_KEEP=<hashes>` names; graphics keep theirs. Their
/// writes to buffer views of the heap stay inside the view
/// (`victory_shader::emit::Options::store_guard_all`); their reads are not
/// checked. One pipeline a program, unchecked. With
/// `VICTORY_METAL_AB=bounds_all` two ([`Second::Bounds`]): in half A (64
/// presents) each is translated and built as without the switch, with the
/// checks and no guard (`VICTORY_METAL_NOBOUNDS`'s programs as ever), in B
/// with the guards and without the checks. Read once; said once.
pub(crate) fn nobounds_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_METAL_NOBOUNDS_ALL").ok().as_deref(), false);
        if on {
            tracing::info!(kept = ?bounds_kept(), "VICTORY_METAL_NOBOUNDS_ALL=1: compute programs are built without bounds checks, their writes kept inside their views");
        }
        on
    })
}

/// `VICTORY_METAL_BOUNDS_KEEP`'s programs. An unreadable list keeps every
/// program's checks (`None`): it was to keep some.
fn bounds_kept() -> Option<&'static [String]> {
    static LIST: OnceLock<Option<Vec<String>>> = OnceLock::new();
    LIST.get_or_init(|| {
        nobounds(&std::env::var("VICTORY_METAL_BOUNDS_KEEP").unwrap_or_default())
            .map_err(|bad| tracing::warn!(bad, "VICTORY_METAL_BOUNDS_KEEP: not a list of 16-digit hashes; every program keeps its bounds checks"))
            .ok()
    })
    .as_deref()
}

/// Whether [`nobounds_all`] takes the compute program of hash `hash`.
fn nobounds_all_takes(hash: &str) -> bool {
    nobounds_all() && bounds_kept().is_some_and(|kept| !kept.iter().any(|h| h == hash))
}

/// [`nobounds_all_takes`] for a program's first translation and pipeline: in
/// a run of halves those are as without the switch.
pub(crate) fn nobounds_all_hash(hash: &str) -> bool {
    !bounds_all_halves() && nobounds_all_takes(hash)
}

/// `VICTORY_METAL_AB=bounds_all` with [`nobounds_all`].
fn bounds_all_halves() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("VICTORY_METAL_AB").is_ok_and(|ab| ab.trim() == "bounds_all");
        if asked && !nobounds_all() {
            tracing::warn!("VICTORY_METAL_AB=bounds_all does nothing: its switch (VICTORY_METAL_NOBOUNDS_ALL=1) is off");
        }
        asked && nobounds_all()
    })
}

/// How compute program `hash` is built for its bounds checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bounds {
    /// With them.
    Checked,
    /// Without them, alone.
    Unchecked,
    /// With them, and a second pipeline without.
    Both,
}

/// [`Bounds`] of program `hash`, with [`nobounds_all`] or without it (and in
/// a run of its halves as without it: the other half's is [`Second::Bounds`]).
pub(crate) fn bounds_of(hash: &str) -> Bounds {
    bounds_by(nobounds_hash(hash), (nobounds_all() && !bounds_all_halves()).then(|| nobounds_all_hash(hash)))
}

/// `listed` by `VICTORY_METAL_NOBOUNDS`; `all`: the other switch, where it is
/// on, and whether it takes the program.
fn bounds_by(listed: bool, all: Option<bool>) -> Bounds {
    match all {
        None if listed => Bounds::Both,
        None | Some(false) => Bounds::Checked,
        Some(true) => Bounds::Unchecked,
    }
}

/// How many programs `VICTORY_METAL_NOBOUNDS` lists.
pub(crate) fn nobounds_count() -> usize {
    nobounds_list().len()
}

/// Whether `VICTORY_METAL_NOBOUNDS` lists the program of hash `hash`.
pub(crate) fn nobounds_hash(hash: &str) -> bool {
    nobounds_list().iter().any(|h| h == hash)
}

/// Whether typed buffer views whose start is off Metal's 16-byte grid get
/// native entries, their shaders adding the view's gap to every typed index
/// (`victory_shader::emit::Options::typed_gap`): `VICTORY_METAL_TYPED_FOLD=1`
/// with `VICTORY_METAL_TYPED=1`. Off by default.
pub(crate) fn typed_gap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_METAL_TYPED") && crate::switch::on("VICTORY_METAL_TYPED_FOLD"))
}

/// Whether a size query on a writable image asks for level 0 in every
/// program (`victory_shader::emit::Options::uav_size_level0`): only with
/// `VICTORY_UAV_SIZE_LEVEL0=1`. D3DMetal answers the undefined level DXC
/// writes with a size of 0 (measured: `uav_size_tests` in `victory-shader`),
/// so the title's 35 programs that compute with such a size are wrong
/// without it (`notes/uav-size.md`). Off by default until the picture with
/// it is checked. A list of shader hashes instead of `1` turns it on for
/// those programs only ([`uav_size_level0_for`]).
pub(crate) fn uav_size_level0() -> bool {
    uav_size_rule().0
}

/// mac (`VICTORY_FOG_FIX=1`, off by default): the title's fog classifier
/// lists no tile past the visible grid (`victory_shader::emit::Options::fog_fix`;
/// from WinMac 3c6cd9a, GPL-3.0-or-later).
pub(crate) fn fog_fix() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_FOG_FIX");
        if on {
            tracing::info!("VICTORY_FOG_FIX=1: the fog classifier lists no tile past the visible grid");
        }
        on
    })
}

/// mac (`VICTORY_WATER_FIX=1`, off by default): seven of the water's programs
/// read nothing the host did not write
/// (`victory_shader::emit::Options::water_fix`; from WinMac 49279d0,
/// GPL-3.0-or-later).
pub(crate) fn water_fix() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_WATER_FIX");
        if on {
            tracing::info!("VICTORY_WATER_FIX=1: the water's programs read nothing the host did not write");
        }
        on
    })
}

/// mac (`VICTORY_METAL_NARROW_OR=1`, off by default; the native Metal backend
/// on an Apple7 GPU alone): a bit that a program sets in one step in a picture
/// of 8 bits a texel lands in that texel
/// (`victory_shader::emit::Options::narrow_or`), where three quarters of them
/// went into the memory behind the picture.
pub(crate) fn narrow_or() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_METAL_NARROW_OR");
        if on {
            tracing::info!("VICTORY_METAL_NARROW_OR=1: a bit set in a picture of 8 bits a texel lands in that texel");
        }
        on
    })
}

/// `VICTORY_METAL_BARRIER_AFTER_PIPES=<hash,...>` (unset by default): compute
/// programs with a barrier after each of their dispatches. With
/// `VICTORY_METAL_SERIAL_COMPUTE=0` dispatches overlap unless the title asks
/// for a barrier, and it asks for none between the clear of the exposure
/// histogram (d511f57ab09c0a90) and what counts into it.
/// From WinMac 3056cd6 (dartersfloss, GPL-3.0-or-later).
pub(crate) fn barrier_after(hash: &str) -> bool {
    static PIPES: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    let pipes = PIPES.get_or_init(|| {
        let set = hashes(&std::env::var("VICTORY_METAL_BARRIER_AFTER_PIPES").unwrap_or_default());
        if !set.is_empty() {
            tracing::info!(programs = ?set, "VICTORY_METAL_BARRIER_AFTER_PIPES: a barrier after each dispatch of these");
        }
        set
    });
    !pipes.is_empty() && pipes.contains(&hash.to_ascii_lowercase())
}

/// The program hashes of a comma-separated list, trimmed, in lower case.
fn hashes(raw: &str) -> std::collections::HashSet<String> {
    raw.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()
}

/// Whether this program gets the level-0 size query: with
/// `VICTORY_UAV_SIZE_LEVEL0=1`, or when the variable lists its hash (16
/// digits, as `shader translated` lines print it; several with commas), to
/// try the change on one program at a time.
pub(crate) fn uav_size_level0_for(hash: &str) -> bool {
    let (all, only) = uav_size_rule();
    *all || only.iter().any(|h| h == hash)
}

fn uav_size_rule() -> &'static (bool, Vec<String>) {
    static RULE: OnceLock<(bool, Vec<String>)> = OnceLock::new();
    RULE.get_or_init(|| {
        let rule = uav_size(std::env::var("VICTORY_UAV_SIZE_LEVEL0").ok().as_deref());
        if rule.0 {
            tracing::info!("VICTORY_UAV_SIZE_LEVEL0=1: size queries on writable images ask for level 0");
        } else if !rule.1.is_empty() {
            tracing::info!(
                programs = ?rule.1,
                "VICTORY_UAV_SIZE_LEVEL0: size queries on writable images ask for level 0 in these programs only"
            );
        }
        rule
    })
}

/// `VICTORY_UAV_SIZE_LEVEL0`'s rule: `1` is every program; a list of
/// 16-digit shader hashes is those programs; anything else is off.
fn uav_size(value: Option<&str>) -> (bool, Vec<String>) {
    let value = value.unwrap_or_default().trim();
    if value == "1" {
        return (true, Vec::new());
    }
    let hashes: Vec<String> = value.split(',').map(|h| h.trim().to_ascii_lowercase()).collect();
    if hashes.iter().all(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit())) {
        (false, hashes)
    } else {
        (false, Vec::new())
    }
}

/// Whether a console wave64 program whose hand-overs across the halves
/// sit in code only some lanes run is translated with those skips left
/// out, every lane walking the skipped code with its EXEC bit clear
/// (`victory_shader::emit::walk`, `victory_shader::emit::Options::halves_walk`;
/// `notes/ray-tracing-plan.md`, "Tiled sun-shadow programs"): only with
/// `VICTORY_HALVES_WALK=1`, and only together with
/// `VICTORY_HALVES_EXCHANGE=1` (alone it changes nothing, and is then left
/// out of the cache key too). Exact where it applies; a program it does
/// not make exact is translated as without it.
pub(crate) fn walk() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_HALVES_WALK").ok().as_deref(), false);
        if on && exchange() {
            tracing::info!(
                "VICTORY_HALVES_WALK=1: every lane walks the skips around a hand-over across 32-lane halves, where that makes the program exact"
            );
        } else if on {
            tracing::warn!("VICTORY_HALVES_WALK=1 does nothing without VICTORY_HALVES_EXCHANGE=1");
        }
        on && exchange()
    })
}

/// Whether a title copy recorded in a list keeps its order with the
/// commands before it that read what it changes, and the longest read
/// range looked at: only with `VICTORY_COPY_ORDER=split` (every range) or
/// `split:<bytes>` (ranges of at most so many bytes).
///
/// On the console a list's copies (`CopyBufferRegion`, buffer
/// `CopyResource`, `CopyMemoryToMemoryX`) and its draws and dispatches run
/// in their order. Here every copy of a host submission is done on the CPU
/// before its first GPU command, into the one host copy of each buffer, so
/// a command recorded before such a copy ran with the bytes meant for the
/// commands after it (the title's TAA passes worked on a quarter of the
/// screen, `notes/uav-size.md`, "Copy order"). With the switch the title
/// list is cut at such a copy (`crate::list`) and a queue's piece is split
/// there into two host submissions (`crate::host::copy_order_parts`): the
/// first has run on the GPU before the copy is made. `0`, `keep` and
/// anything else leave it off (the diagnostics of `crate::host` read the
/// same variable).
///
/// This is side A of `VICTORY_AB` (`crate::ab`); what a list records reads
/// its title list's side ([`copy_order_split_at`]).
pub(crate) fn copy_order_split() -> Option<usize> {
    #[cfg(test)]
    if tests::FORCED_COPY_ORDER.load(std::sync::atomic::Ordering::Relaxed) > 0 {
        return Some(usize::MAX);
    }
    static RULE: OnceLock<Option<usize>> = OnceLock::new();
    *RULE.get_or_init(|| {
        let rule = copy_order(std::env::var("VICTORY_COPY_ORDER").ok().as_deref());
        match rule {
            Some(usize::MAX) => tracing::info!(
                "VICTORY_COPY_ORDER=split: a title copy that changes what earlier commands of its submission read starts a new host submission"
            ),
            Some(bytes) => tracing::info!(
                bytes,
                "VICTORY_COPY_ORDER=split:<bytes>: a title copy that changes a range of at most so many bytes that earlier commands of its submission read starts a new host submission"
            ),
            None => {}
        }
        rule
    })
}

/// mac: [`copy_order_split`] on `VICTORY_AB` side `b` (`crate::ab`): side
/// B is off where A splits, else every range, or `=<value>` by the rule.
pub(crate) fn copy_order_split_at(b: bool) -> Option<usize> {
    let a = copy_order_split();
    crate::ab::value_at(
        "VICTORY_COPY_ORDER",
        b,
        a,
        |a| if a.is_some() { None } else { Some(usize::MAX) },
        |v| copy_order(Some(v)),
    )
}

/// `VICTORY_COPY_ORDER`'s rule for the split: `split` is every read range,
/// `split:<bytes>` those of at most `bytes` (1 or more); anything else is
/// off.
fn copy_order(value: Option<&str>) -> Option<usize> {
    match value?.trim().strip_prefix("split")? {
        "" => Some(usize::MAX),
        bound => bound.strip_prefix(':')?.parse().ok().filter(|&bytes| bytes > 0),
    }
}

/// How the clamps of indirect draws are recorded (`crate::indirect`):
/// whether the clamps of a run of indirect draws go to the host list before
/// the one that draws, and whether a run's clamps are then one dispatch.
/// Both only with `VICTORY_BATCH_CLAMPS=1`; `hoist` moves the clamps and
/// leaves each a dispatch of its own (to tell the two steps apart in a
/// run). Off by default: each clamp is a dispatch of ours just before its
/// draw, about 4,200 a world frame, each between two draws.
///
/// This is side A of `VICTORY_AB` (`crate::ab`); lists read their title
/// list's side ([`batch_clamps_at`]).
pub(crate) fn batch_clamps() -> [bool; 2] {
    static ON: OnceLock<[bool; 2]> = OnceLock::new();
    *ON.get_or_init(|| {
        let [hoist, batch] = clamps(std::env::var("VICTORY_BATCH_CLAMPS").ok().as_deref());
        if hoist {
            tracing::info!(
                batch,
                "VICTORY_BATCH_CLAMPS: the clamps of a run of indirect draws go to the host list before it (batch: as one dispatch a run)"
            );
        }
        [hoist, batch]
    })
}

/// mac: [`batch_clamps`] on `VICTORY_AB` side `b` (`crate::ab`), a title
/// list's from its reset: side B is off where A hoists, else both, or
/// `=<value>` by the rule.
pub(crate) fn batch_clamps_at(b: bool) -> [bool; 2] {
    crate::ab::value_at(
        "VICTORY_BATCH_CLAMPS",
        b,
        batch_clamps(),
        |a| if a[0] { [false, false] } else { [true, true] },
        |v| clamps(Some(v)),
    )
}

/// `VICTORY_BATCH_CLAMPS`'s rule: hoisted, batched. `1` is both, `hoist`
/// the first alone; anything else is off.
fn clamps(value: Option<&str>) -> [bool; 2] {
    match value.map(str::trim) {
        Some("1") => [true, true],
        Some("hoist") => [true, false],
        _ => [false, false],
    }
}

/// Whether the clamps of indirect dispatches go to the host list before
/// too, as those of draws do with `VICTORY_BATCH_CLAMPS` (`crate::indirect`,
/// `crate::list`): `VICTORY_DISPATCH_CLAMPS=1`, and only where
/// `VICTORY_BATCH_CLAMPS` hoists (`1` batches them, `hoist` leaves each a
/// dispatch of its own). A run of them ends at the title's next barrier,
/// pipeline sync, copy, clear or immediate write, not at its dispatches.
/// Off by default: each indirect dispatch has a clamp of ours just before
/// it, about 960 a frame at the prison.
///
/// mac: on `VICTORY_AB` side `b` (`crate::ab`; false is the switch as set),
/// a title list's from its reset: asked for on that side (the opposite of
/// side A's asking, or `=<value>`), and only where that side hoists
/// ([`batch_clamps_at`]: a toggle of the draws' clamps takes these along).
pub(crate) fn dispatch_clamps_at(b: bool) -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        let asked = dispatch_rule(std::env::var("VICTORY_DISPATCH_CLAMPS").ok().as_deref());
        if asked && batch_clamps()[0] {
            tracing::info!(
                batch = batch_clamps()[1],
                "VICTORY_DISPATCH_CLAMPS: the clamps of a run of indirect dispatches go to the host list before it too (a run ends at the title's next barrier)"
            );
        } else if asked {
            tracing::warn!("VICTORY_DISPATCH_CLAMPS=1 does nothing without VICTORY_BATCH_CLAMPS=1 or hoist");
        }
        asked
    });
    crate::ab::flag_at("VICTORY_DISPATCH_CLAMPS", b, asked, |v| dispatch_rule(Some(v))) && batch_clamps_at(b)[0]
}

/// Whether the clamps of a run of indirect dispatches are one dispatch of
/// ours in the title's own host list (`crate::indirect::dispatch_batch`):
/// `VICTORY_DISPATCH_BATCH=1`, off by default (from ryriiiigh's
/// notmytempo). The run ends where `VICTORY_DISPATCH_CLAMPS`'s does, but
/// the title list is not cut: the first dispatch of a run records the
/// batch, the others add their entry to its table. Where
/// `VICTORY_DISPATCH_CLAMPS` hoists a dispatch's clamp, that comes first.
///
/// mac: on `VICTORY_AB` side `b` (`crate::ab`), a title list's from its
/// reset, as [`dispatch_clamps_at`].
pub(crate) fn dispatch_batch_at(b: bool) -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        let asked = dispatch_rule(std::env::var("VICTORY_DISPATCH_BATCH").ok().as_deref());
        if asked {
            tracing::info!(
                "VICTORY_DISPATCH_BATCH=1: the clamps of a run of indirect dispatches are one dispatch in the title's list (a run ends at the title's next barrier)"
            );
        }
        asked
    });
    crate::ab::flag_at("VICTORY_DISPATCH_BATCH", b, asked, |v| dispatch_rule(Some(v)))
}

/// Whether every BVH node test misses without reading the node
/// (`victory_shader::emit::Options::bvh_miss`): `VICTORY_BVH_MISS=1`, as in
/// trustno1-coder 24a479d3. Off by default. This line holds the structure
/// builder back, so the title's reflection rays walk memory that was never
/// built: at the boat, whole 8x8 tiles of the reflections came back dark
/// once the denoiser's history reached the lighting (`VICTORY_PLACED_TWIN`;
/// run 08-32-25 of 27 November without the ray binning pass had none).
pub(crate) fn bvh_miss() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_BVH_MISS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("VICTORY_BVH_MISS=1: every BVH node test misses without reading the node (the title's rays find nothing)");
        }
        on
    })
}

/// Whether a vector buffer load through a descriptor a program builds
/// around its own constant table reads the table
/// (`victory_shader::emit::Options::code_table_loads`):
/// `VICTORY_CODE_TABLE_LOADS=1`, from LakshanSivakumar/Native-Victory-macOS
/// 578eb743. Off by default: such a load is a missing value, as before.
/// There it left the display LUT one value and the world flat grey.
pub(crate) fn code_table_loads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_CODE_TABLE_LOADS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("VICTORY_CODE_TABLE_LOADS=1: buffer loads through a descriptor around the code's constant table read the table");
        }
        on
    })
}

/// Whether a read of title memory that crosses onto the next 64 KiB page
/// reads that page's copy (`victory_shader::emit::Options::cross_page_reads`):
/// `VICTORY_CROSS_PAGE_READS=1`, from VIctory-macOS PR #595 (5311f00c, open
/// when taken). Off by default: the dwords past the first page then read
/// through its copy, 0 where another copy follows, as before.
pub(crate) fn cross_page_reads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_CROSS_PAGE_READS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("VICTORY_CROSS_PAGE_READS=1: a title-memory read that crosses onto the next page reads that page's copy");
        }
        on
    })
}

/// Whether the dwords of one console load are read four a call
/// (`victory_shader::emit::Options::wide_loads`): bit 64 of
/// `VICTORY_SHADER_OPT`, as in 64bitMango 759c4d6b and
/// fxceless/victory-fork (a number, decimal or `0x` hex; its other bits are
/// the fork's and not read here). Off by default. 64bitMango measured 19
/// to 29 ms less GPU time of about 150 in a recorded frame on the same Wine
/// and D3DMetal route.
pub(crate) fn wide_loads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env = std::env::var("VICTORY_SHADER_OPT").ok();
        let on = match env.as_deref() {
            Some(v) => shader_opt_wide(Some(v)),
            None => {
                #[cfg(windows)]
                {
                    crate::metal::on()
                }
                #[cfg(not(windows))]
                {
                    false
                }
            }
        };
        if on {
            tracing::info!("wide_loads on: the dwords of one console load are read four a call where that is exact");
        }
        on
    })
}

/// `VICTORY_SHADER_OPT`'s bit 64; off when unset or unreadable.
fn shader_opt_wide(value: Option<&str>) -> bool {
    let bits = value.map(str::trim).and_then(|v| match v.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => v.parse().ok(),
    });
    bits.is_some_and(|b: u32| b & 64 != 0)
}

/// The clean-up passes over each translated module
/// (`victory_shader::emit::Options::shader_clean`; from notmytempo's
/// `emit/bitcode/opt.rs`): `VICTORY_SHADER_CLEAN=1` takes the original seven,
/// unless `VICTORY_SHADER_CLEAN_PASSES` names some (a mask of
/// `victory_shader::emit::clean`'s bits, decimal or `0x` hex: 1 dead code,
/// 2 constants and identities, 4 one instruction for one value, 8 what a
/// branch taken says, 16 one read for one place within a block (from notmytempo),
/// plus these two from WinMac #609 and #610: 64 old
/// values go where nothing reads them, 128 the halves of a wave do not meet
/// for nothing). Further bits require an explicit mask: 256 with 128 also
/// omits barriers for a branch each thread can take by
/// itself. And two from #611: 512 two ways that join only to part again on the
/// same condition stay apart, 1024 a branch round a few instructions that may
/// as well run goes. And, not run in the title yet: 32 a place of the host's own
/// tables is read once and not again in every block (after WinMac 67a7236), 2048
/// a read of a wave's first lane of what every lane holds alike is the lane's
/// own value. Off by default. Exact: fewer instructions, the same results. It
/// changes every translation, so the first run with it translates every
/// program again.
pub(crate) fn shader_clean() -> u32 {
    static PASSES: OnceLock<u32> = OnceLock::new();
    *PASSES.get_or_init(|| {
        let on = std::env::var("VICTORY_SHADER_CLEAN").ok();
        let passes = std::env::var("VICTORY_SHADER_CLEAN_PASSES").ok();
        let passes = shader_clean_passes(on.as_deref(), passes.as_deref());
        if passes != 0 {
            tracing::info!(passes, "VICTORY_SHADER_CLEAN=1: translated modules get the clean-up passes (notmytempo, WinMac)");
        }
        passes
    })
}

/// [`shader_clean`]'s passes from the two variables; 0 (off) unless the
/// first is `1`, the original SebMac set unless the second is a number.
fn shader_clean_passes(on: Option<&str>, passes: Option<&str>) -> u32 {
    if on.map(str::trim) != Some("1") {
        return 0;
    }
    let all = victory_shader::emit::clean::ALL;
    let mask = passes.map(str::trim).and_then(|v| match v.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => v.parse().ok(),
    });
    mask.map_or(all, |m: u32| m & victory_shader::emit::clean::EVERY)
}

#[cfg(test)]
mod shader_clean_tests {
    use super::shader_clean_passes;

    #[test]
    fn the_clean_up_switch_is_off_or_names_its_passes() {
        let all = victory_shader::emit::clean::ALL;
        assert_eq!(shader_clean_passes(None, None), 0);
        assert_eq!(shader_clean_passes(Some("0"), Some("31")), 0);
        assert_eq!(shader_clean_passes(Some("on"), None), 0);
        assert_eq!(shader_clean_passes(Some(" 1 "), None), all);
        assert_eq!(shader_clean_passes(Some("1"), Some("lots")), all);
        assert_eq!(shader_clean_passes(Some("1"), Some("6")), 6);
        assert_eq!(shader_clean_passes(Some("1"), Some("0x1")), 1);
        assert_eq!(shader_clean_passes(Some("1"), Some("0xffff")), victory_shader::emit::clean::EVERY);
        assert_eq!(shader_clean_passes(Some("1"), Some("192")), victory_shader::emit::clean::NEED | victory_shader::emit::clean::MEET);
        assert_eq!(all, 223);
        assert_eq!(shader_clean_passes(Some("1"), Some("449")), 449);
        assert_eq!(shader_clean_passes(Some("1"), Some("0x1c1")), 449);
        assert_eq!(shader_clean_passes(Some("1"), Some("4096")), 0);
        assert_eq!(shader_clean_passes(Some("1"), Some("0")), 0);
    }
}

#[cfg(test)]
mod wide_load_tests {
    use super::shader_opt_wide;

    #[test]
    fn the_shader_opt_bit_is_read_or_off() {
        assert!(!shader_opt_wide(None));
        assert!(!shader_opt_wide(Some("0")));
        assert!(shader_opt_wide(Some(" 64 ")));
        assert!(shader_opt_wide(Some("0x40")));
        assert!(shader_opt_wide(Some("127")));
        assert!(!shader_opt_wide(Some("31")), "the fork's other bits are not this one");
        assert!(!shader_opt_wide(Some("on")));
    }
}

/// From build 404 (VIctory Metal, `VICTORY_F16_NATIVE`): the programs that
/// take both build 404's native binary16 arithmetic ([`native_f16`]) and its
/// shorter exact roundings ([`f16_lean`]). `compute` (or `cs`): the compute
/// programs only, as 404 ships and measured it (scripted drive on this M1
/// Max, 1280x720 to 1920x1080: 10.61 against 10.31 title frames a second,
/// 95th percentile 127.8 against 137.5 ms, 4 and 5 drives), the others keeping
/// their translations and cache entries (`crate::shader_cache`'s `options_of`).
/// `1`: every program. Unset, `0` or anything else: none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum F16Native {
    Off,
    Compute,
    All,
}

pub(crate) fn f16_native() -> F16Native {
    static SCOPE: OnceLock<F16Native> = OnceLock::new();
    *SCOPE.get_or_init(|| {
        let value = std::env::var("VICTORY_F16_NATIVE").ok();
        let scope = f16_native_scope(value.as_deref());
        match scope {
            F16Native::Compute => tracing::info!("VICTORY_F16_NATIVE=compute: compute programs take native binary16 arithmetic and the shorter exact f16 roundings"),
            F16Native::All => tracing::info!("VICTORY_F16_NATIVE=1: every program takes native binary16 arithmetic and the shorter exact f16 roundings"),
            F16Native::Off if value.as_deref().is_some_and(|v| !matches!(v.trim(), "" | "0" | "off")) => {
                tracing::warn!(value = value.as_deref().unwrap_or_default(), "VICTORY_F16_NATIVE: expected compute or 1: off");
            }
            F16Native::Off => {}
        }
        scope
    })
}

fn f16_native_scope(value: Option<&str>) -> F16Native {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("compute" | "cs") => F16Native::Compute,
        Some("1" | "on" | "all") => F16Native::All,
        _ => F16Native::Off,
    }
}

#[cfg(test)]
mod f16_native_tests {
    use super::{F16Native, f16_native_scope};

    #[test]
    fn the_scope_is_compute_every_program_or_none() {
        assert_eq!(f16_native_scope(None), F16Native::Off);
        assert_eq!(f16_native_scope(Some("")), F16Native::Off);
        assert_eq!(f16_native_scope(Some("0")), F16Native::Off);
        assert_eq!(f16_native_scope(Some("pixel")), F16Native::Off);
        assert_eq!(f16_native_scope(Some("compute")), F16Native::Compute);
        assert_eq!(f16_native_scope(Some(" CS ")), F16Native::Compute);
        assert_eq!(f16_native_scope(Some("1")), F16Native::All);
    }
}

/// Whether f16 results take the shorter exact roundings
/// (`victory_shader::emit::Options::f16_lean`, `lower::f16_lean` there): only
/// with `VICTORY_F16_LEAN=1`. The same bits as the default forms.
pub(crate) fn f16_lean() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_F16_LEAN").ok().as_deref(), false)
            || f16_native() == F16Native::All;
        if on {
            tracing::info!("VICTORY_F16_LEAN=1: f16 narrowing by an f32 addition, fused f16 multiply-adds through a round-to-odd sum");
        }
        on
    })
}

/// Whether f16 sums, differences, products and multiply-adds are the host's
/// binary16 arithmetic (`victory_shader::emit::Options::native_f16`,
/// `lower::native16` there): only with `VICTORY_NATIVE_F16=1`. Exact where the
/// host's binary16 ALU rounds once to nearest even and keeps denormals:
/// measured on an M1 Max (2 December 2026, 1M operand triples biased toward
/// rounding midpoints: fused multiply-add, product and sum 0 wrong), unlike
/// the conversion `VICTORY_F16_HOST` relies on, which truncates there too.
pub(crate) fn native_f16() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_NATIVE_F16").ok().as_deref(), false)
            || f16_native() == F16Native::All;
        if on {
            tracing::info!("VICTORY_NATIVE_F16=1: f16 sums, products and multiply-adds are the host's binary16 arithmetic");
        }
        on
    })
}

/// From notmytempo (credit ryriiiigh): whether 16-bit float results are the
/// host's conversion and the fused `v_fma_f16` an f32 multiply-add before it
/// (`victory_shader::emit::Options::f16_host`, `lower::host16` there): only
/// with `VICTORY_F16_HOST=1`. The results are the exact forms' where the
/// host's conversion rounds to nearest even and keeps f16 denormals, apart
/// from a fused multiply-add whose f32 sum lands on an f16 midpoint (one
/// f16 ulp). D3DMetal's conversion is measured by
/// `tools/macos/f16-host-probe.sh`. Measured 30 Nov on the M4 Pro: D3DMetal's
/// f32-to-f16 conversion truncates (217,095 of about 508,000 probed inputs
/// one f16 step toward zero), so the switch is not exact here and must stay
/// off (`notes/shader-compare.md`, last section).
pub(crate) fn f16_host() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_F16_HOST").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_F16_HOST=1: 16-bit float results go through the host's conversion, fused f16 multiply-adds through an f32 multiply-add");
        }
        on
    })
}

/// mac: whether a built-in fractional constant of a 16-bit source is read as
/// the 16-bit number (`victory_shader::emit::Options::f16_const`): only with
/// `VICTORY_SHADER_F16_CONST=1`. A correction of the translation (the
/// lowering gave such a source the 32-bit constant, whose low half is 0):
/// 45 places in 23 programs of the title by a review's count, two of them
/// the largest compute programs of the light. It changes the picture, so it
/// is off until a pair of runs has shown it; the shader cache keys on it.
pub(crate) fn f16_const() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_SHADER_F16_CONST").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_SHADER_F16_CONST=1: a built-in fractional constant of a 16-bit source is the 16-bit number (v_pack_b32_f16, the half sources of v_fma_mix)");
        }
        on
    })
}

/// mac: whether a first-lane read under an EXEC the program narrowed without
/// a branch reads the first lane still on
/// (`victory_shader::emit::Options::first_active`, 32-lane compute programs):
/// only with `VICTORY_FIRST_ACTIVE_LANE=1`. A correction, not a speed-up; the
/// shader cache keys on it.
pub(crate) fn first_active() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_FIRST_ACTIVE_LANE").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_FIRST_ACTIVE_LANE=1: a first-lane read under a narrowed EXEC reads EXEC's first lane (compute programs of 32-lane waves)");
        }
        on
    })
}

/// From notmytempo's `quad_pick` (credit ryriiiigh): whether quad
/// permutations in pixel and mesh programs that swap lanes across X, Y or
/// the diagonal, read one lane or none are one quad operation instead of
/// four quad reads and a select
/// (`victory_shader::emit::Options::quad_swap`, `lower::quad_swap` there):
/// only with `VICTORY_QUAD_SWAP=1`. Exact.
pub(crate) fn quad_swap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = setting(std::env::var("VICTORY_QUAD_SWAP").ok().as_deref(), false);
        if on {
            tracing::info!("VICTORY_QUAD_SWAP=1: quad swaps and broadcasts are one quad operation");
        }
        on
    })
}

/// `VICTORY_DISPATCH_CLAMPS`'s rule: on only for `1`.
fn dispatch_rule(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// Whether view heaps' censuses (`crate::bindless::Viewed`) take their lock
/// less (`crate::census_fast`): the ranges a heap's unordered views write
/// are kept apart and their answer kept until they change, so a list's
/// heap-writing draws no longer walk every range of the census under its
/// lock at each barrier, and a heap sync enters the slots of a pass a batch
/// at a time, not one lock a slot. Only with `VICTORY_CENSUS_FAST=1`, read
/// once (at the first view heap). What a slot shows, what a submission
/// refreshes and what widened views get stay as they are.
pub(crate) fn census_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = census_rule(std::env::var("VICTORY_CENSUS_FAST").ok().as_deref());
        if on {
            tracing::info!(
                "VICTORY_CENSUS_FAST=1: view heap censuses keep their unordered ranges apart with a kept answer, and heap syncs enter their slots in batches"
            );
        }
        on
    })
}

/// `VICTORY_CENSUS_FAST`'s rule: on only for `1`.
fn census_rule(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// From ScarlettMac 4921b7e6: whether a submission's refresh of a buffer
/// range none of whose pages the title wrote since the host copy took them
/// is left out (`VICTORY_SYNC_EPOCH=1`, `crate::shadow::Shadow::synced`):
/// `Shadow::update` would copy nothing there, and asking costs the copy's
/// locks and a place in the submission's batch. Off (unset, `0`, or
/// anything else): every request is refreshed, as before. Nothing with
/// `VICTORY_FLIGHTS=1`, where refreshes are asked for while the submission
/// before still runs and its copy-back can still change title memory.
///
/// mac: `VICTORY_AB=VICTORY_SYNC_EPOCH` (`crate::ab`) flips it per range
/// asked; refused with `VICTORY_FLIGHTS=1` ([`ab_blocked`]).
pub(crate) fn sync_epoch(flights: impl FnOnce() -> bool) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let a = *ON.get_or_init(|| {
        let asked = epoch(std::env::var("VICTORY_SYNC_EPOCH").ok().as_deref());
        let on = asked && !flights();
        if on {
            tracing::info!(
                "VICTORY_SYNC_EPOCH=1: a refresh of a buffer range no page of changed since the copy took it is left out"
            );
        } else if asked {
            tracing::warn!("VICTORY_SYNC_EPOCH=1 does nothing with VICTORY_FLIGHTS=1");
        }
        on
    });
    crate::ab::flag("VICTORY_SYNC_EPOCH", a, |v| epoch(Some(v)))
}

/// [`sync_epoch`]'s rule: `1` turns it on; every other value leaves it off.
fn epoch(value: Option<&str>) -> bool {
    setting(value, false)
}

/// From ScarlettMac 4921b7e6: `VICTORY_TEXTURE_WORKERS`'s rule
/// (`crate::texture`'s worker threads): a count of 2 or more, at most the
/// CPUs, asks for that many; anything else (and unset) leaves the quarter
/// of the CPUs, four at most, as before. `None` where that is fewer than
/// two: the work runs on the submitting thread.
pub(crate) fn texture_workers(value: Option<&str>, cpus: usize) -> Option<usize> {
    let threads = match value.and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(asked) if asked >= 2 => asked.min(cpus.max(1)),
        _ => (cpus / 4).clamp(1, 4),
    };
    (threads >= 2).then_some(threads)
}

/// Whether a heap sync pass also holds the census updates of the slots
/// `HostHeap::mirror` and `HostHeap::make_null` make in it, and enters them
/// a batch at a time (`crate::bindless::Pass`, `crate::census_fast::Hold`)
/// instead of one census lock a slot. Only with `VICTORY_CENSUS_BATCH=1`
/// and `VICTORY_CENSUS_FAST=1` (whose tickets keep a slot's last making),
/// read once (at the first view heap). Every held update is entered before
/// the pass returns.
pub(crate) fn census_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = census_rule(std::env::var("VICTORY_CENSUS_BATCH").ok().as_deref());
        let on = asked && census_fast();
        if on {
            tracing::info!(
                "VICTORY_CENSUS_BATCH=1: heap sync passes hold the census updates of mirror and make_null too, \
                 entered 256 at a time and before the pass returns"
            );
        } else if asked {
            tracing::warn!("VICTORY_CENSUS_BATCH=1 does nothing without VICTORY_CENSUS_FAST=1");
        }
        on
    })
}

/// Whether block-compressed host textures are made castable only to their
/// sRGB partner (`crate::resource::castable_metal`, VIctory-macOS #499):
/// Metal views block-compressed memory only in its own compression and
/// aborts the process (SIGABRT `0x80000101`) on a view in another; Series
/// 1.0.2.1 reuses BC5 memory as BC7 in the world. Such memory then gets its
/// own host texture, as on hosts that refuse castable lists, and a copy that
/// asked for a same-family cast (BC5 UNORM as SNORM) no longer finds it in the
/// list. Only with `VICTORY_METAL_BC_CASTS=1` and under Wine (`wine`, asked
/// only then), read once (at the first colour host texture).
pub(crate) fn metal_bc_casts(wine: impl FnOnce() -> bool) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = bc_casts_rule(std::env::var("VICTORY_METAL_BC_CASTS").ok().as_deref());
        let on = asked && wine();
        if on {
            tracing::info!(
                "VICTORY_METAL_BC_CASTS=1: block-compressed host textures are castable only to their sRGB partner; \
                 memory viewed in another compression gets its own host texture"
            );
        } else if asked {
            tracing::warn!("VICTORY_METAL_BC_CASTS=1 does nothing outside Wine");
        }
        on
    })
}

/// Whether a list's buffer barriers take the UAV writes since the last one
/// into its widened history in place (`crate::host::widened_in_place`,
/// VIctory-macOS #520): the old way copies the whole history and the new
/// writes into a list made for `crate::widened::sync` at every barrier that
/// has widened RGB32 views to refresh (about 90,000 writes and 2 MB in
/// hackgods' world frames, 50 to 90 ms a frame of growing and freeing heap
/// blocks), and makes the list of a barrier's expanded writes again each
/// time. In place, the buffers stay with the list, and keep their room from
/// one use to the next. The same writes reach `sync` in the same order.
/// Only with `VICTORY_WIDENED_IN_PLACE=1`, read once (at the first barrier).
///
/// This is side A of `VICTORY_AB` (`crate::ab`); a host list reads its
/// title list's side from its reset to its close ([`widened_in_place_at`]).
pub(crate) fn widened_in_place() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = in_place_rule(std::env::var("VICTORY_WIDENED_IN_PLACE").ok().as_deref());
        if on {
            tracing::info!(
                "VICTORY_WIDENED_IN_PLACE=1: buffer barriers take new UAV writes into the widened history without copying it"
            );
        }
        on
    })
}

/// mac: [`widened_in_place`] on `VICTORY_AB` side `b` (`crate::ab`).
pub(crate) fn widened_in_place_at(b: bool) -> bool {
    crate::ab::flag_at("VICTORY_WIDENED_IN_PLACE", b, widened_in_place(), |v| in_place_rule(Some(v)))
}

/// From VIctory-macOS #436 (82587a26): whether a write snapshot keeps only
/// the bytes each declared GPU write newly covers
/// (`crate::snapshot_spans::Spans`), instead of merging overlapping
/// declarations into one segment copied again whenever it grows. Only for
/// unmarked writes (marked ones keep no snapshot). Only with
/// `VICTORY_SNAPSHOT_SPANS=1`, read once.
///
/// mac: `VICTORY_AB=VICTORY_SNAPSHOT_SPANS` (`crate::ab`): a snapshot keeps
/// the form its first capture took until copy-back empties it
/// (`crate::shadow::Shadow::writing`), so a flip changes the next ones.
pub(crate) fn snapshot_spans() -> bool {
    #[cfg(test)]
    if tests::SPANS_HERE.with(std::cell::Cell::get) {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    let a = *ON.get_or_init(|| {
        let on = spans_rule(std::env::var("VICTORY_SNAPSHOT_SPANS").ok().as_deref());
        if on {
            tracing::info!(
                "VICTORY_SNAPSHOT_SPANS=1: write snapshots copy only the bytes no earlier declaration of the submission took (VIctory-macOS #436)"
            );
        }
        on
    });
    crate::ab::flag("VICTORY_SNAPSHOT_SPANS", a, |v| spans_rule(Some(v)))
}

/// `VICTORY_SNAPSHOT_SPANS`'s rule: on only for `1`.
fn spans_rule(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// Whether descriptor heap syncs (`crate::descriptor::sync_heaps`,
/// `crate::descriptor::host::sync_fast`) scan dirty pages in parallel with
/// verified-block fast skips, copy staged CPU descriptors via
/// `CopyDescriptorsSimple`, precompute `descriptor_as_data` words, skip
/// same-buffer retirements, and update the bindless census in place. Off
/// unless `VICTORY_HEAP_SYNC_FAST=1`.
///
/// mac: `VICTORY_AB=VICTORY_HEAP_SYNC_FAST` (`crate::ab`): read per heap-sync
/// pass; both sides leave `HostHeap` and `Viewed` in the same state.
pub(crate) fn heap_sync_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let a = *ON.get_or_init(|| {
        let on = heap_sync_fast_rule(std::env::var("VICTORY_HEAP_SYNC_FAST").ok().as_deref());
        if on {
            tracing::info!(
                "VICTORY_HEAP_SYNC_FAST=1: heap syncs batch dirty pages, stage buffer views for CopyDescriptorsSimple, skip same-buffer retirements, and update census slots in place"
            );
        }
        on
    });
    crate::ab::flag("VICTORY_HEAP_SYNC_FAST", a, |v| heap_sync_fast_rule(Some(v)))
}

fn heap_sync_fast_rule(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// Whether marked and snapshot copy-backs scan 8 bytes at a time, batch
/// marked-page tracker and guard locks, and write back only coalesced changed
/// byte spans (`crate::copy_back_spans`, `crate::shadow::copy_back_fast`).
/// Worker splitting stays under `VICTORY_COPY_BACK_SPLIT`. Off unless
/// `VICTORY_COPY_BACK_SPANS=1`.
///
/// mac: `VICTORY_AB=VICTORY_COPY_BACK_SPANS` (`crate::ab`): read per copy-back
/// call, and both sides leave `Shadow` and page guards in the same state.
pub(crate) fn copy_back_spans() -> bool {
    #[cfg(test)]
    if tests::COPY_BACK_SPANS_HERE.with(std::cell::Cell::get) {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    let a = *ON.get_or_init(|| {
        let on = copy_back_spans_rule(std::env::var("VICTORY_COPY_BACK_SPANS").ok().as_deref());
        if on {
            tracing::info!(
                "VICTORY_COPY_BACK_SPANS=1: marked and snapshot copy-backs word-scan pages, batch marked-page guard locks, and write back only changed byte spans"
            );
        }
        on
    });
    crate::ab::flag("VICTORY_COPY_BACK_SPANS", a, |v| copy_back_spans_rule(Some(v)))
}

/// `VICTORY_COPY_BACK_SPANS`'s rule: on only for `1`.
fn copy_back_spans_rule(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// From VIctory-macOS #452 (18f33b86): whether a title copy made while a
/// submission is prepared (not into memory shown at two addresses) makes
/// only the pending refreshes whose queued ranges reach its window, leaving
/// the others queued until the submission's flush (`crate::host`,
/// `Batch::title_copied`). Off: every title copy makes all pending
/// refreshes first, as before. Only with `VICTORY_FLUSH_OVERLAPPING=1`, read
/// once.
///
/// mac: `VICTORY_AB=VICTORY_FLUSH_OVERLAPPING` (`crate::ab`): a submission's
/// batch takes the side once, when it is made.
pub(crate) fn flush_overlapping() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let a = *ON.get_or_init(|| {
        let on = overlapping_rule(std::env::var("VICTORY_FLUSH_OVERLAPPING").ok().as_deref());
        if on {
            tracing::info!(
                "VICTORY_FLUSH_OVERLAPPING=1: a title copy makes only the pending refreshes it can change (VIctory-macOS #452)"
            );
        }
        on
    });
    crate::ab::flag("VICTORY_FLUSH_OVERLAPPING", a, |v| overlapping_rule(Some(v)))
}

/// `VICTORY_FLUSH_OVERLAPPING`'s rule: on only for `1`.
fn overlapping_rule(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// `VICTORY_METAL_BC_CASTS`'s rule: on only for `1`.
fn bc_casts_rule(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// `VICTORY_WIDENED_IN_PLACE`'s rule: on only for `1`.
fn in_place_rule(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// What a heap sync does with a slot it finds rewritten with a view of a
/// placed texture (`VICTORY_PLACED_AT_ONCE`, notes/flicker.md). Without it
/// the slot is left null until a shader has read it: one submission of
/// zeros for the draws that pick it by index, an object black for a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlacedAtOnce {
    /// Unset, empty or `0`: as before.
    Off,
    /// `1`: the slot is made at once when the texture's host texture is
    /// made already (making the view then makes no texture).
    Made,
    /// `keep`: as `1`, and a slot that held a host view keeps it until a
    /// shader has read the slot (the old texture for that submission
    /// instead of zeros; the title moving a texture leaves the same texels).
    Keep,
    /// `all`: every such slot is made at once, its texture made if it is
    /// not yet (the host textures the null rule spares: memory).
    All,
    /// `read`: as `keep`, and a slot a shader read through the heap in the
    /// last `VICTORY_PLACED_READ_FRAMES` frames is made at once as with
    /// `all` (`crate::placed_read`).
    Read,
}

impl PlacedAtOnce {
    /// Whether a view whose host texture is made is made at once.
    pub(crate) fn made(self) -> bool {
        self != PlacedAtOnce::Off
    }

    /// Whether a slot left for later keeps the host view it held (`keep`,
    /// and `read` for the slots it does not make at once).
    pub(crate) fn keeps(self) -> bool {
        matches!(self, PlacedAtOnce::Keep | PlacedAtOnce::Read)
    }
}

/// `VICTORY_PLACED_AT_ONCE`'s rule.
fn placed_rule(value: Option<&str>) -> PlacedAtOnce {
    match value.map(str::trim) {
        Some("1") => PlacedAtOnce::Made,
        Some("keep") => PlacedAtOnce::Keep,
        Some("all") => PlacedAtOnce::All,
        Some("read") => PlacedAtOnce::Read,
        _ => PlacedAtOnce::Off,
    }
}

/// `VICTORY_PLACED_AT_ONCE`, read once ([`PlacedAtOnce`]).
///
/// mac: `VICTORY_AB=VICTORY_PLACED_AT_ONCE` (`crate::ab`): side B is off
/// where A is on, else `all`, or `=<value>`; read once a slot a heap sync
/// makes. A slot made either way stays valid the other way: a view made at
/// once stays until the slot is rewritten, a slot left null is made when a
/// shader reads it.
pub(crate) fn placed_at_once() -> PlacedAtOnce {
    #[cfg(test)]
    if let Some(mode) = tests::PLACED_HERE.with(std::cell::Cell::get) {
        return mode;
    }
    static ON: OnceLock<PlacedAtOnce> = OnceLock::new();
    let a = *ON.get_or_init(|| {
        let mode = placed_rule(std::env::var("VICTORY_PLACED_AT_ONCE").ok().as_deref());
        match mode {
            PlacedAtOnce::Off => {}
            PlacedAtOnce::Made => tracing::info!(
                "VICTORY_PLACED_AT_ONCE=1: heap slots rewritten with views of placed textures whose host texture is made are made at once, not left null until read"
            ),
            PlacedAtOnce::Keep => tracing::info!(
                "VICTORY_PLACED_AT_ONCE=keep: as =1, and a slot that showed a view keeps it until a shader reads the slot, not null"
            ),
            PlacedAtOnce::All => tracing::info!(
                "VICTORY_PLACED_AT_ONCE=all: every heap slot rewritten with a view of a placed texture is made at once, its texture made if need be"
            ),
            // Its line is `crate::placed_read`'s, with the window.
            PlacedAtOnce::Read => {}
        }
        mode
    });
    crate::ab::value(
        "VICTORY_PLACED_AT_ONCE",
        a,
        |a| if a.made() { PlacedAtOnce::Off } else { PlacedAtOnce::All },
        |v| placed_rule(Some(v)),
    )
}

/// Which views a record names whole instead of through the view table
/// (`crate::descriptor::inline`, after fxceless's fork):
/// `VICTORY_VIEW_INLINE=1`, constant buffer views; `all`, also views of
/// placed memory. Unset or `0`: every view is a table entry, as before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewInline {
    Off,
    Constants,
    All,
}

/// `VICTORY_VIEW_INLINE`'s rule.
fn view_inline_rule(value: Option<&str>) -> ViewInline {
    match value.map(str::trim) {
        Some("1") => ViewInline::Constants,
        Some("all") => ViewInline::All,
        _ => ViewInline::Off,
    }
}

/// `VICTORY_VIEW_INLINE`, read once ([`ViewInline`]).
pub(crate) fn view_inline() -> ViewInline {
    static ON: OnceLock<ViewInline> = OnceLock::new();
    *ON.get_or_init(|| {
        let mode = view_inline_rule(std::env::var("VICTORY_VIEW_INLINE").ok().as_deref());
        match mode {
            ViewInline::Off => {}
            ViewInline::Constants => tracing::info!(
                "VICTORY_VIEW_INLINE=1: constant buffer views are named whole in their records, not entries of the view table"
            ),
            ViewInline::All => tracing::info!(
                "VICTORY_VIEW_INLINE=all: constant buffer views and views of placed memory are named whole in their records, not entries of the view table"
            ),
        }
        mode
    })
}

#[cfg(test)]
mod view_inline_tests {
    use super::{ViewInline, view_inline_rule};

    #[test]
    fn views_are_entries_unless_the_switch_says_otherwise() {
        assert_eq!(view_inline_rule(None), ViewInline::Off);
        assert_eq!(view_inline_rule(Some("0")), ViewInline::Off);
        assert_eq!(view_inline_rule(Some("yes")), ViewInline::Off);
        assert_eq!(view_inline_rule(Some("1")), ViewInline::Constants);
        assert_eq!(view_inline_rule(Some(" all ")), ViewInline::All);
    }
}

#[cfg(test)]
mod census_tests {
    use super::{bc_casts_rule, census_rule, in_place_rule};

    #[test]
    fn metal_bc_casts_are_off_unless_it_is_1() {
        for off in [None, Some(""), Some("0"), Some("yes"), Some("2")] {
            assert!(!bc_casts_rule(off), "{off:?}");
        }
        assert!(bc_casts_rule(Some("1")) && bc_casts_rule(Some(" 1 ")));
    }

    #[test]
    fn widened_in_place_is_off_unless_it_is_1() {
        for off in [None, Some(""), Some("0"), Some("yes"), Some("2")] {
            assert!(!in_place_rule(off), "{off:?}");
        }
        assert!(in_place_rule(Some("1")) && in_place_rule(Some(" 1 ")));
    }

    #[test]
    fn the_census_switch_is_off_unless_it_is_1() {
        for off in [None, Some(""), Some("0"), Some("yes"), Some("true"), Some("2")] {
            assert!(!census_rule(off), "{off:?}");
        }
        assert!(census_rule(Some("1")));
        assert!(census_rule(Some(" 1 ")));
    }

    #[test]
    fn placed_views_at_once_are_off_by_default() {
        use super::{PlacedAtOnce, placed_rule};
        for off in [None, Some(""), Some("0"), Some("yes"), Some("true"), Some("2"), Some("Keep")] {
            assert_eq!(placed_rule(off), PlacedAtOnce::Off, "{off:?}");
            assert!(!placed_rule(off).made());
        }
        assert_eq!(placed_rule(Some(" 1 ")), PlacedAtOnce::Made);
        assert_eq!(placed_rule(Some("keep")), PlacedAtOnce::Keep);
        assert_eq!(placed_rule(Some("all")), PlacedAtOnce::All);
        assert_eq!(placed_rule(Some(" read ")), PlacedAtOnce::Read);
        assert!(
            [PlacedAtOnce::Made, PlacedAtOnce::Keep, PlacedAtOnce::All, PlacedAtOnce::Read].iter().all(|m| m.made())
        );
        // `read` keeps a slot's old view where it does not make it at once.
        assert_eq!(
            [PlacedAtOnce::Off, PlacedAtOnce::Made, PlacedAtOnce::Keep, PlacedAtOnce::All, PlacedAtOnce::Read]
                .map(PlacedAtOnce::keeps),
            [false, false, true, false, true]
        );
        // Read once; the tests never set it.
        if std::env::var_os("VICTORY_PLACED_AT_ONCE").is_none() {
            assert_eq!(super::placed_at_once(), PlacedAtOnce::Off);
        }
    }

    #[test]
    fn the_census_batch_is_off_by_default() {
        // Read once; the tests never set it.
        if std::env::var_os("VICTORY_CENSUS_BATCH").is_none() {
            assert!(!super::census_batch());
        }
    }
}

#[cfg(test)]
mod clamp_tests {
    use super::{clamps, dispatch_rule};

    #[test]
    fn the_clamp_switch_is_off_unless_it_is_1_or_hoist() {
        for off in [None, Some(""), Some("0"), Some("yes"), Some("batch"), Some("2")] {
            assert_eq!(clamps(off), [false, false], "{off:?}");
        }
        assert_eq!(clamps(Some("1")), [true, true]);
        assert_eq!(clamps(Some(" 1 ")), [true, true]);
        assert_eq!(clamps(Some("hoist")), [true, false]);
    }

    #[test]
    fn the_dispatch_clamp_switch_is_off_unless_it_is_1() {
        for off in [None, Some(""), Some("0"), Some("yes"), Some("hoist"), Some("2")] {
            assert!(!dispatch_rule(off), "{off:?}");
        }
        assert!(dispatch_rule(Some("1")));
        assert!(dispatch_rule(Some(" 1 ")));
    }
}

/// mac: `VICTORY_AB` (`crate::ab`): side B of each switch read here. The
/// tests set none of these switches, so side A is each one's default.
#[cfg(test)]
mod ab_tests {
    use super::*;

    /// Runs `f` with `VICTORY_AB=<toggle>` on side `b` on this thread.
    fn with(toggle: &str, b: bool, f: impl FnOnce()) {
        crate::ab::force(Some(crate::ab::parse(toggle).unwrap()), b);
        f();
        crate::ab::force(None, false);
    }

    fn unset(names: &[&str]) -> bool {
        names.iter().all(|n| std::env::var_os(n).is_none())
    }

    #[test]
    fn on_off_switches_read_the_opposite_or_the_value_on_side_b() {
        if !unset(&["VICTORY_FLUSH_OVERLAPPING", "VICTORY_SNAPSHOT_SPANS", "VICTORY_HEAP_SYNC_FAST", "VICTORY_COPY_BACK_SPANS", "VICTORY_SYNC_EPOCH", "VICTORY_WIDENED_IN_PLACE"]) {
            return;
        }
        assert!(!flush_overlapping() && !snapshot_spans() && !heap_sync_fast() && !copy_back_spans() && !sync_epoch(|| false) && !widened_in_place());
        with("VICTORY_FLUSH_OVERLAPPING:10", true, || assert!(flush_overlapping()));
        with("VICTORY_FLUSH_OVERLAPPING:10", false, || assert!(!flush_overlapping(), "side A: as set"));
        with("VICTORY_FLUSH_OVERLAPPING=0:10", true, || assert!(!flush_overlapping(), "=0 on side B: off (A/A)"));
        with("VICTORY_SNAPSHOT_SPANS:10", true, || {
            assert!(snapshot_spans());
            assert!(!flush_overlapping(), "another switch keeps side A");
        });
        with("VICTORY_HEAP_SYNC_FAST:10", true, || {
            assert!(heap_sync_fast());
            assert!(!snapshot_spans(), "another switch keeps side A");
        });
        with("VICTORY_COPY_BACK_SPANS:10", true, || {
            assert!(copy_back_spans());
            assert!(!snapshot_spans(), "another switch keeps side A");
        });
        with("VICTORY_SYNC_EPOCH:10", true, || assert!(sync_epoch(|| false)));
        // A list's side, not the side now.
        with("VICTORY_WIDENED_IN_PLACE:10", false, || {
            assert!(widened_in_place_at(true) && !widened_in_place_at(false));
        });
    }

    #[test]
    fn quick_sync_flips_only_its_views() {
        if !unset(&["VICTORY_QUICK_SYNC"]) {
            return;
        }
        let a = quick_sync(|| true);
        with("VICTORY_QUICK_SYNC:10", true, || assert_eq!(quick_sync(|| true), [a[0], !a[1]]));
        with("VICTORY_QUICK_SYNC=views:10", true, || assert_eq!(quick_sync(|| true), [a[0], true]));
        with("VICTORY_QUICK_SYNC=0:10", true, || assert_eq!(quick_sync(|| true), [a[0], false]));
    }

    #[test]
    fn placed_views_are_made_at_once_on_side_b_where_side_a_leaves_them() {
        if !unset(&["VICTORY_PLACED_AT_ONCE"]) {
            return;
        }
        assert_eq!(placed_at_once(), PlacedAtOnce::Off);
        with("VICTORY_PLACED_AT_ONCE:10", true, || assert_eq!(placed_at_once(), PlacedAtOnce::All));
        with("VICTORY_PLACED_AT_ONCE=keep:10", true, || assert_eq!(placed_at_once(), PlacedAtOnce::Keep));
        with("VICTORY_PLACED_AT_ONCE=read:10", true, || assert_eq!(placed_at_once(), PlacedAtOnce::Read));
    }

    #[test]
    fn clamps_flip_per_list_and_take_the_dispatch_clamps_along() {
        if !unset(&["VICTORY_BATCH_CLAMPS", "VICTORY_DISPATCH_CLAMPS"]) {
            return;
        }
        assert_eq!(batch_clamps_at(false), [false, false]);
        with("VICTORY_BATCH_CLAMPS:10", false, || {
            assert_eq!(batch_clamps_at(true), [true, true], "a list on side B");
            assert_eq!(batch_clamps_at(false), [false, false], "a list on side A");
            assert!(!dispatch_clamps_at(true), "dispatch clamps not asked for: off on both sides");
        });
        with("VICTORY_BATCH_CLAMPS=hoist:10", false, || assert_eq!(batch_clamps_at(true), [true, false]));
        // Dispatch clamps asked for on side B only hoist where side B hoists.
        with("VICTORY_DISPATCH_CLAMPS:10", false, || {
            assert!(!dispatch_clamps_at(true), "side A does not hoist the draws' clamps");
        });
    }

    #[test]
    fn the_copy_order_split_flips_per_list() {
        if !unset(&["VICTORY_COPY_ORDER"]) || tests::FORCED_COPY_ORDER.load(std::sync::atomic::Ordering::Relaxed) > 0 {
            return;
        }
        assert_eq!(copy_order_split_at(false), None);
        with("VICTORY_COPY_ORDER:10", false, || {
            // (Another test may force the split on meanwhile: then both are.)
            if tests::FORCED_COPY_ORDER.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                assert_eq!(copy_order_split_at(true), Some(usize::MAX));
                assert_eq!(copy_order_split_at(false), None);
            }
        });
        with("VICTORY_COPY_ORDER=split:4096:10", false, || {
            if tests::FORCED_COPY_ORDER.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                assert_eq!(copy_order_split_at(true), Some(4096));
            }
        });
    }
}

/// [`lock_writers`]' rule: helper lanes, low keys.
fn writers(value: Option<&str>, default: bool) -> [bool; 2] {
    match value {
        Some("helpers") => [true, false],
        value => [setting(value, default); 2],
    }
}

/// `VICTORY_ASYNC_HEAP_SYNC`'s rule (`crate::descriptor::ahead`): off when
/// unset, empty or `0`; else on, and the milliseconds between a round of
/// the heap sync and the next while the GPU still runs: 8 for `1` (or
/// anything that is no number), a larger number for itself.
pub(crate) fn heap_sync_pause(value: Option<&str>) -> Option<u64> {
    match value {
        None | Some("" | "0") => None,
        Some(v) => Some(v.parse::<u64>().ok().filter(|&ms| ms > 1).unwrap_or(8)),
    }
}

/// `VICTORY_HEAP_LOCKS`'s rule (`crate::descriptor::slots`): whether a host
/// heap's slots get locks of their own, and whether lock waits and made
/// slots are counted. Unset, empty or `0`: neither, as before; `count`:
/// the one lock as before, counted; anything else: both.
pub(crate) fn heap_locks(value: Option<&str>) -> [bool; 2] {
    match value {
        None | Some("" | "0") => [false, false],
        Some("count") => [false, true],
        Some(_) => [true, true],
    }
}

/// `VICTORY_HEAP_SYNC_THREADS`'s rule (`crate::descriptor::pool`): the
/// threads a heap sync makes a pass's changed slots on, its own among them;
/// 1 is the syncing thread alone, as before. Unset, no number, 0 or 1: 1;
/// a larger number: itself, `most` at most. Always 1 unless the heap's
/// slots have locks of their own (`split`, `VICTORY_HEAP_LOCKS=1`).
pub(crate) fn heap_sync_threads(value: Option<&str>, split: bool, most: usize) -> usize {
    let asked = value.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(1);
    if split { asked.clamp(1, most.max(1)) } else { 1 }
}

/// mac: what `VICTORY_ALIAS_PHYSICAL` asks of the title's physical pages
/// (stage 2, `notes/alias-physical-design.md`; `crate::alias::physical_heap`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AliasPhysical {
    /// Unset, empty or `0`: nothing, not even the counts (`crate::physical_runs`);
    /// each section is a pagefile section, as before.
    Off,
    /// `count`, or a value that names nothing built: stage 2's counts alone.
    Count,
    /// `cpu`: each section is backed by a CPU-visible D3D12 heap and every
    /// title view of its pages is remapped onto it (VIctory-macOS #275's
    /// section heap): the heap backing alone, with the counts; the GPU still
    /// reads the pages through host copies.
    Cpu,
    /// `gpu`: `cpu`, and one reserved buffer per piece of each placeholder
    /// reservation, tiled from the heaps as the title maps its pages
    /// (`crate::alias_physical`). A range that is one unbroken run of one
    /// section's pages is a view of a placed buffer over that section's heap
    /// (canonical: every title address of a page reaches one GPU range);
    /// other ranges in one piece are views of the piece.
    Gpu,
    /// `gpu-tiles`: `gpu` without the section views: every range in one piece
    /// is a view of the piece (I4's order, for comparison).
    GpuTiles,
    /// `gpu-single`: `gpu-tiles`, but a range with a page shown at two or
    /// more addresses keeps its copy (`notes/alias-physical-design.md` §3).
    GpuSingle,
    /// `verify`: `gpu`'s heaps, pieces, tile flushes and views, but nothing
    /// is drawn through the views: every lookup keeps its host copy, as with
    /// the switch off, and each view `gpu` would have bound is checked on the
    /// CPU against the title's bytes (`crate::alias_verify`,
    /// `notes/alias-physical-debug.md`).
    Verify,
    /// `verify-tiles`: `verify` in `gpu-tiles`' order (no section views).
    VerifyTiles,
    /// `gpu-sections`: `gpu`'s views of sections alone: no reserved pieces,
    /// no tile mappings, no sink and no flush. A range that is one run of one
    /// section's pages is a view of the placed buffer over the section's heap
    /// (every title address of a page reaches that one GPU range); every other
    /// range keeps its host copy, as with the switch off
    /// (`notes/alias-physical-debug.md`, "One range per page").
    GpuSections,
    /// `verify-sections`: `verify` for `gpu-sections` (views of sections only,
    /// checked, never drawn through).
    VerifySections,
    /// `gpu-ranges-old`: `gpu` with I4b's rule for views beside copies (a
    /// lookup over tiles views of the other kind hold keeps a copy, and
    /// nothing else), for comparison with the one-range rule.
    GpuRangesOld,
    /// `verify-ranges-old`: `verify` with I4b's rule, as `gpu-ranges-old`.
    VerifyRangesOld,
}

impl AliasPhysical {
    /// Whether the title's sections get heaps.
    pub(crate) fn heaps(self) -> bool {
        matches!(
            self,
            AliasPhysical::Cpu
                | AliasPhysical::Gpu
                | AliasPhysical::GpuTiles
                | AliasPhysical::GpuSingle
                | AliasPhysical::Verify
                | AliasPhysical::VerifyTiles
                | AliasPhysical::GpuSections
                | AliasPhysical::VerifySections
                | AliasPhysical::GpuRangesOld
                | AliasPhysical::VerifyRangesOld
        )
    }

    /// Whether the GPU side is on (`crate::alias_physical`): the GPU reads the
    /// pages through views of the sections' heaps and (but `gpu-sections`)
    /// of the reservations' pieces, or (`verify`) their views are checked
    /// and not used.
    pub(crate) fn gpu(self) -> bool {
        matches!(
            self,
            AliasPhysical::Gpu
                | AliasPhysical::GpuTiles
                | AliasPhysical::GpuSingle
                | AliasPhysical::Verify
                | AliasPhysical::VerifyTiles
                | AliasPhysical::GpuSections
                | AliasPhysical::VerifySections
                | AliasPhysical::GpuRangesOld
                | AliasPhysical::VerifyRangesOld
        )
    }

    /// Whether the reservations get pieces, reserved buffers tiled from the
    /// heaps as the title maps its pages (all GPU modes but `gpu-sections`
    /// and `verify-sections`, which never map a tile).
    pub(crate) fn pieces(self) -> bool {
        self.gpu() && !matches!(self, AliasPhysical::GpuSections | AliasPhysical::VerifySections)
    }

    /// Whether runs of a section's pages are views of the section's heap
    /// (`=gpu`, canonical views first; `=verify` checks them).
    pub(crate) fn canonical(self) -> bool {
        matches!(
            self,
            AliasPhysical::Gpu
                | AliasPhysical::Verify
                | AliasPhysical::GpuSections
                | AliasPhysical::VerifySections
                | AliasPhysical::GpuRangesOld
                | AliasPhysical::VerifyRangesOld
        )
    }

    /// Whether a heap tile is reached through one GPU range at most while
    /// views reach it (`crate::one_range`): all canonical modes but
    /// `gpu-ranges-old` and `verify-ranges-old`, which keep I4b's rule.
    pub(crate) fn one_range(self) -> bool {
        self.canonical() && !matches!(self, AliasPhysical::GpuRangesOld | AliasPhysical::VerifyRangesOld)
    }

    /// Whether the views are only checked, never drawn through (`verify`,
    /// `verify-tiles`, `verify-sections`, `verify-ranges-old`).
    pub(crate) fn verify(self) -> bool {
        matches!(
            self,
            AliasPhysical::Verify
                | AliasPhysical::VerifyTiles
                | AliasPhysical::VerifySections
                | AliasPhysical::VerifyRangesOld
        )
    }

    /// The switch as written.
    pub(crate) fn name(self) -> &'static str {
        match self {
            AliasPhysical::Off => "VICTORY_ALIAS_PHYSICAL unset",
            AliasPhysical::Count => "VICTORY_ALIAS_PHYSICAL=count",
            AliasPhysical::Cpu => "VICTORY_ALIAS_PHYSICAL=cpu",
            AliasPhysical::Gpu => "VICTORY_ALIAS_PHYSICAL=gpu",
            AliasPhysical::GpuTiles => "VICTORY_ALIAS_PHYSICAL=gpu-tiles",
            AliasPhysical::GpuSingle => "VICTORY_ALIAS_PHYSICAL=gpu-single",
            AliasPhysical::Verify => "VICTORY_ALIAS_PHYSICAL=verify",
            AliasPhysical::VerifyTiles => "VICTORY_ALIAS_PHYSICAL=verify-tiles",
            AliasPhysical::GpuSections => "VICTORY_ALIAS_PHYSICAL=gpu-sections",
            AliasPhysical::VerifySections => "VICTORY_ALIAS_PHYSICAL=verify-sections",
            AliasPhysical::GpuRangesOld => "VICTORY_ALIAS_PHYSICAL=gpu-ranges-old",
            AliasPhysical::VerifyRangesOld => "VICTORY_ALIAS_PHYSICAL=verify-ranges-old",
        }
    }
}

/// mac: `VICTORY_WITHHELD_COPIES` (`notes/alias-physical-debug.md`, "Withheld
/// writes"): which ranges written by programs using title memory stop being
/// written through an alias (`VICTORY_ALIAS_BUFFERS`) or a view
/// (`VICTORY_ALIAS_PHYSICAL=gpu`) and get a host copy instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WithheldCopies {
    /// Unset, empty or `0`: none, as before (withheld writes through an
    /// alias or a view are in title memory and stay).
    Off,
    /// `1`: a range in which a withheld write landed in title memory, from
    /// then on (carved at the submission's finish).
    Evidence,
    /// `all`: every range such a program binds for unordered access through
    /// a root view, before it is bound, whether its writes are withheld or
    /// not (for comparison).
    All,
}

/// [`WithheldCopies`], read once.
pub(crate) fn withheld_copies() -> WithheldCopies {
    static RULE: OnceLock<WithheldCopies> = OnceLock::new();
    *RULE.get_or_init(|| {
        let value = std::env::var("VICTORY_WITHHELD_COPIES").ok();
        let rule = withheld_copies_rule(value.as_deref());
        if rule != WithheldCopies::Off {
            tracing::info!(
                "VICTORY_WITHHELD_COPIES={}: {} gets a host copy, never an alias or a view, so that what \
                 programs using title memory write while it is withheld stays out of title memory; frame line \
                 'withheld writes'",
                value.as_deref().unwrap_or_default().trim(),
                if rule == WithheldCopies::All {
                    "every range such a program binds for unordered access through a root view"
                } else {
                    "a range in which a withheld write landed in title memory, from then on,"
                }
            );
        }
        rule
    })
}

fn withheld_copies_rule(value: Option<&str>) -> WithheldCopies {
    match value.map(str::trim) {
        Some("1") => WithheldCopies::Evidence,
        Some("all") => WithheldCopies::All,
        _ => WithheldCopies::Off,
    }
}

/// [`AliasPhysical`], read once (at the title's first `xmem` call that asks).
/// Any other value gives the counts alone, with a warning.
pub(crate) fn alias_physical() -> AliasPhysical {
    static RULE: OnceLock<AliasPhysical> = OnceLock::new();
    *RULE.get_or_init(|| {
        let value = std::env::var("VICTORY_ALIAS_PHYSICAL").ok();
        let (rule, known) = alias_physical_rule(value.as_deref());
        if !known {
            tracing::warn!(
                "VICTORY_ALIAS_PHYSICAL={}: not one of count, cpu, gpu, gpu-tiles, gpu-single, gpu-sections, gpu-ranges-old, \
                 verify, verify-tiles, verify-sections and verify-ranges-old; stage 2's counts alone",
                value.as_deref().unwrap_or_default()
            );
        }
        if rule != AliasPhysical::Off {
            tracing::info!(
                "VICTORY_ALIAS_PHYSICAL: stage 2's counts of the title's physical pages, in the physical pages line"
            );
        }
        rule
    })
}

/// [`alias_physical`]'s rule, and whether the value names something built.
fn alias_physical_rule(value: Option<&str>) -> (AliasPhysical, bool) {
    match value.map(str::trim) {
        None | Some("" | "0") => (AliasPhysical::Off, true),
        Some("count") => (AliasPhysical::Count, true),
        Some("cpu") => (AliasPhysical::Cpu, true),
        Some("gpu") => (AliasPhysical::Gpu, true),
        Some("gpu-tiles") => (AliasPhysical::GpuTiles, true),
        Some("gpu-single") => (AliasPhysical::GpuSingle, true),
        Some("verify") => (AliasPhysical::Verify, true),
        Some("verify-tiles") => (AliasPhysical::VerifyTiles, true),
        Some("gpu-sections") => (AliasPhysical::GpuSections, true),
        Some("verify-sections") => (AliasPhysical::VerifySections, true),
        Some("gpu-ranges-old") => (AliasPhysical::GpuRangesOld, true),
        Some("verify-ranges-old") => (AliasPhysical::VerifyRangesOld, true),
        Some(_) => (AliasPhysical::Count, false),
    }
}

/// A switch's state: `0` off, `1` on, anything else (and unset) `default`.
fn setting(value: Option<&str>, default: bool) -> bool {
    match value {
        Some("0") => false,
        Some("1") => true,
        _ => default,
    }
}

/// mac: why `VICTORY_AB` (`crate::ab`) cannot flip switch `name` in this
/// run (side B's `value`, if given), asked at the first present: a side
/// the switch's own rules refuse would measure nothing, or a picture the
/// line never runs with.
#[cfg(windows)]
pub(crate) fn ab_blocked(name: &str, value: Option<&str>) -> Option<String> {
    let _ = value;
    match name {
        "VICTORY_SYNC_EPOCH" if crate::host::unwaited::flights::on() => {
            Some("VICTORY_SYNC_EPOCH does nothing with VICTORY_FLIGHTS=1".to_owned())
        }
        "VICTORY_DISPATCH_CLAMPS" if !batch_clamps()[0] => {
            Some("VICTORY_DISPATCH_CLAMPS does nothing without VICTORY_BATCH_CLAMPS=1 or hoist".to_owned())
        }
        // `crate::alias` turns the aliasing on only with the split: off on
        // side B, commands before a title copy into aliased memory would
        // read its new bytes.
        "VICTORY_COPY_ORDER" if crate::alias::enabled() && copy_order_split_at(true).is_none() => Some(
            "VICTORY_ALIAS_BUFFERS is on, which needs VICTORY_COPY_ORDER=split on both sides \
             (side B may be =split:<bytes>)"
                .to_owned(),
        ),
        _ => None,
    }
}

/// The cache key `build` for translations made with these settings. A
/// setting that is off adds nothing, so the entries made without it stay
/// the ones read.
pub(crate) fn key(
    build: &[u8; 32],
    early_depth: bool,
    lock_writers: [bool; 2],
    lds_order: bool,
    exchange: bool,
    uav_size_level0: bool,
    walk: bool,
) -> [u8; 32] {
    if !early_depth
        && lock_writers == [false; 2]
        && !lds_order
        && !exchange
        && !uav_size_level0
        && !walk
    {
        return *build;
    }
    let mut h = blake3::Hasher::new();
    h.update(build);
    if early_depth {
        h.update(b"early depth");
    }
    if lock_writers[0] {
        h.update(b"atomic lock helpers");
    }
    if lock_writers[1] {
        h.update(b"atomic lock keys");
    }
    if lds_order {
        h.update(b"lds order");
    }
    if exchange {
        h.update(b"halves exchange");
    }
    if uav_size_level0 {
        h.update(b"uav size level 0");
    }
    if walk {
        h.update(b"halves walk");
    }
    *h.finalize().as_bytes()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{
        AliasPhysical, WithheldCopies, alias_physical_rule, withheld_copies_rule, copy_order, epoch, heap_locks, copy_back_spans_rule, heap_sync_fast_rule, heap_sync_pause,
        heap_sync_threads, key, overlapping_rule, quick, setting, spans_rule, texture_workers,
        uav_size, whole_wave_lds, writers,
    };

    #[test]
    fn a_list_of_programs_is_trimmed_and_in_lower_case() {
        assert!(super::hashes("").is_empty() && super::hashes(" , ,").is_empty());
        let set = super::hashes(" D511F57AB09C0A90 , 214cae4f6e1ef745, ");
        assert_eq!(set.len(), 2);
        assert!(set.contains("d511f57ab09c0a90") && set.contains("214cae4f6e1ef745"));
    }

    #[test]
    fn alias_physical_counts_only_when_set() {
        assert!(AliasPhysical::Gpu.heaps() && AliasPhysical::Gpu.gpu());
        assert!(AliasPhysical::Gpu.canonical() && !AliasPhysical::Gpu.verify());
        for tiles in [AliasPhysical::GpuTiles, AliasPhysical::GpuSingle] {
            assert!(tiles.heaps() && tiles.gpu() && !tiles.canonical() && !tiles.verify(), "{tiles:?}");
        }
        // Verify modes run the GPU side's bookkeeping and only check its views.
        let v = AliasPhysical::Verify;
        assert!(v.heaps() && v.gpu() && v.canonical() && v.verify());
        let v = AliasPhysical::VerifyTiles;
        assert!(v.heaps() && v.gpu() && !v.canonical() && v.verify());
        assert!(!AliasPhysical::Cpu.verify() && !AliasPhysical::Count.verify());
        // Sections alone: no pieces, no tiles.
        for s in [AliasPhysical::GpuSections, AliasPhysical::VerifySections] {
            assert!(s.heaps() && s.gpu() && s.canonical() && !s.pieces(), "{s:?}");
        }
        assert!(AliasPhysical::VerifySections.verify() && !AliasPhysical::GpuSections.verify());
        for pieces in [
            AliasPhysical::Gpu,
            AliasPhysical::Verify,
            AliasPhysical::GpuTiles,
            AliasPhysical::GpuSingle,
            AliasPhysical::VerifyTiles,
        ] {
            assert!(pieces.pieces(), "{pieces:?}");
        }
        assert!(!AliasPhysical::Cpu.pieces() && !AliasPhysical::Off.pieces());
        // The one-range rule: every canonical mode but the old ones.
        for one in [
            AliasPhysical::Gpu,
            AliasPhysical::Verify,
            AliasPhysical::GpuSections,
            AliasPhysical::VerifySections,
        ] {
            assert!(one.one_range(), "{one:?}");
        }
        for old in [AliasPhysical::GpuRangesOld, AliasPhysical::VerifyRangesOld] {
            assert!(old.gpu() && old.canonical() && old.pieces() && !old.one_range(), "{old:?}");
        }
        assert!(AliasPhysical::VerifyRangesOld.verify() && !AliasPhysical::GpuRangesOld.verify());
        for tiles in [AliasPhysical::GpuTiles, AliasPhysical::GpuSingle, AliasPhysical::VerifyTiles] {
            assert!(!tiles.one_range(), "{tiles:?}");
        }
        assert!(AliasPhysical::Cpu.heaps() && !AliasPhysical::Cpu.gpu());
        assert!(!AliasPhysical::Count.heaps() && !AliasPhysical::Off.heaps());
        for off in [None, Some(""), Some("0")] {
            assert_eq!(
                alias_physical_rule(off),
                (AliasPhysical::Off, true),
                "{off:?}"
            );
        }
        for (value, rule) in [
            ("count", AliasPhysical::Count),
            (" count ", AliasPhysical::Count),
            ("cpu", AliasPhysical::Cpu),
            (" cpu ", AliasPhysical::Cpu),
            ("gpu", AliasPhysical::Gpu),
            ("gpu-tiles", AliasPhysical::GpuTiles),
            ("gpu-single", AliasPhysical::GpuSingle),
            ("verify", AliasPhysical::Verify),
            (" verify-tiles", AliasPhysical::VerifyTiles),
            ("gpu-sections", AliasPhysical::GpuSections),
            ("verify-sections ", AliasPhysical::VerifySections),
            ("gpu-ranges-old", AliasPhysical::GpuRangesOld),
            ("verify-ranges-old", AliasPhysical::VerifyRangesOld),
        ] {
            assert_eq!(alias_physical_rule(Some(value)), (rule, true), "{value:?}");
        }
        // Any other value: the counts, with a warning.
        for other in [Some("1"), Some("GPU"), Some("CPU"), Some("yes")] {
            assert_eq!(
                alias_physical_rule(other),
                (AliasPhysical::Count, false),
                "{other:?}"
            );
        }
    }

    #[test]
    fn withheld_copies_by_evidence_or_for_all() {
        for off in [None, Some(""), Some("0"), Some("yes"), Some("ALL")] {
            assert_eq!(withheld_copies_rule(off), WithheldCopies::Off, "{off:?}");
        }
        assert_eq!(withheld_copies_rule(Some("1")), WithheldCopies::Evidence);
        assert_eq!(withheld_copies_rule(Some(" 1 ")), WithheldCopies::Evidence);
        assert_eq!(withheld_copies_rule(Some("all")), WithheldCopies::All);
    }

    thread_local! {
        /// `snapshot_spans` is on for this thread's snapshots ([`SpansHere`]).
        pub(crate) static SPANS_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// While it lives, `snapshot_spans` is on for snapshots this thread
    /// starts, as with `VICTORY_SNAPSHOT_SPANS=1` (other threads' tests keep
    /// the default form).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) struct SpansHere;

    impl SpansHere {
        #[cfg_attr(not(windows), allow(dead_code))]
        pub(crate) fn new() -> Self {
            SPANS_HERE.with(|on| on.set(true));
            SpansHere
        }
    }

    impl Drop for SpansHere {
        fn drop(&mut self) {
            SPANS_HERE.with(|on| on.set(false));
        }
    }

    #[test]
    fn heap_sync_fast_is_on_only_when_asked_for() {
        assert!(heap_sync_fast_rule(Some("1")));
        assert!(heap_sync_fast_rule(Some(" 1 ")));
        for off in [None, Some(""), Some("0"), Some("2"), Some("on")] {
            assert!(!heap_sync_fast_rule(off), "{off:?}");
        }
    }

    thread_local! {
        /// `copy_back_spans` is on for this thread's copy-backs ([`CopyBackSpansHere`]).
        pub(crate) static COPY_BACK_SPANS_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) struct CopyBackSpansHere;

    impl CopyBackSpansHere {
        #[cfg_attr(not(windows), allow(dead_code))]
        pub(crate) fn new() -> Self {
            COPY_BACK_SPANS_HERE.with(|on| on.set(true));
            CopyBackSpansHere
        }
    }

    impl Drop for CopyBackSpansHere {
        fn drop(&mut self) {
            COPY_BACK_SPANS_HERE.with(|on| on.set(false));
        }
    }

    #[test]
    fn copy_back_spans_are_on_only_when_asked_for() {
        assert!(copy_back_spans_rule(Some("1")));
        assert!(copy_back_spans_rule(Some(" 1 ")));
        for off in [None, Some(""), Some("0"), Some("2"), Some("on")] {
            assert!(!copy_back_spans_rule(off), "{off:?}");
        }
    }

    thread_local! {
        /// `placed_at_once` on this thread, whatever the environment says
        /// ([`PlacedHere`]).
        pub(crate) static PLACED_HERE: std::cell::Cell<Option<super::PlacedAtOnce>> =
            const { std::cell::Cell::new(None) };
    }

    /// While it lives, `placed_at_once` is `mode` on this thread: for tests
    /// that assert what a heap sync does with a placed view under one rule,
    /// so that `VICTORY_PLACED_AT_ONCE` set for the suite (or `=read`'s
    /// history, one per process, filled by other tests) does not change it.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) struct PlacedHere(Option<super::PlacedAtOnce>);

    impl PlacedHere {
        #[cfg_attr(not(windows), allow(dead_code))]
        pub(crate) fn new(mode: super::PlacedAtOnce) -> Self {
            PlacedHere(PLACED_HERE.with(|here| here.replace(Some(mode))))
        }
    }

    impl Drop for PlacedHere {
        fn drop(&mut self) {
            PLACED_HERE.with(|here| here.set(self.0));
        }
    }

    #[test]
    fn a_placed_rule_pinned_here_holds_on_this_thread_only() {
        use super::{PlacedAtOnce, placed_at_once};
        let outside = placed_at_once();
        {
            let _read = PlacedHere::new(PlacedAtOnce::Read);
            assert_eq!(placed_at_once(), PlacedAtOnce::Read);
            {
                let _off = PlacedHere::new(PlacedAtOnce::Off);
                assert_eq!(placed_at_once(), PlacedAtOnce::Off);
            }
            assert_eq!(placed_at_once(), PlacedAtOnce::Read, "the outer pin is back");
            assert_eq!(std::thread::spawn(placed_at_once).join().unwrap(), outside, "other threads keep theirs");
        }
        assert_eq!(placed_at_once(), outside);
    }

    #[test]
    fn flushing_only_overlapping_refreshes_is_on_only_when_asked_for() {
        assert!(overlapping_rule(Some("1")));
        for off in [None, Some(""), Some("0"), Some("2"), Some("yes")] {
            assert!(!overlapping_rule(off), "{off:?}");
        }
    }

    #[test]
    fn snapshot_spans_are_on_only_when_asked_for() {
        assert!(spans_rule(Some("1")));
        assert!(spans_rule(Some(" 1 ")));
        for off in [None, Some(""), Some("0"), Some("2"), Some("on")] {
            assert!(!spans_rule(off), "{off:?}");
        }
    }

    #[test]
    fn texture_workers_are_a_quarter_of_the_cpus_unless_asked_for() {
        for off in [None, Some(""), Some("0"), Some("1"), Some("many")] {
            assert_eq!(texture_workers(off, 18), Some(4), "{off:?}");
            assert_eq!(texture_workers(off, 14), Some(3), "{off:?}");
            assert_eq!(texture_workers(off, 8), Some(2), "{off:?}");
            assert_eq!(texture_workers(off, 4), None, "{off:?}");
            assert_eq!(texture_workers(off, 1), None, "{off:?}");
        }
        assert_eq!(texture_workers(Some("6"), 18), Some(6));
        assert_eq!(texture_workers(Some(" 6 "), 14), Some(6));
        assert_eq!(texture_workers(Some("64"), 14), Some(14));
        assert_eq!(texture_workers(Some("2"), 18), Some(2));
        // Two asked for on a one-CPU machine: none, as before.
        assert_eq!(texture_workers(Some("2"), 1), None);
    }

    #[test]
    fn the_epoch_skip_is_on_only_when_asked_for() {
        assert!(epoch(Some("1")));
        // Unset, `0`, or a word: every request refreshes, as the bench needs.
        for off in [None, Some(""), Some("0"), Some("2"), Some("on"), Some("yes")] {
            assert!(!epoch(off), "{off:?}");
        }
    }

    /// How many tests have the copy-order split forced on right now.
    pub(crate) static FORCED_COPY_ORDER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// While it lives, `copy_order_split` is on for the process, as with
    /// `VICTORY_COPY_ORDER=split` (other tests then only note what their
    /// lists read).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) struct ForcedCopyOrder;

    #[cfg_attr(not(windows), allow(dead_code))]
    impl ForcedCopyOrder {
        pub(crate) fn on() -> ForcedCopyOrder {
            FORCED_COPY_ORDER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ForcedCopyOrder
        }
    }

    impl Drop for ForcedCopyOrder {
        fn drop(&mut self) {
            FORCED_COPY_ORDER.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[test]
    fn the_copy_order_switch_is_split_with_an_optional_bound() {
        for off in [None, Some(""), Some("0"), Some("1"), Some("keep"), Some("split:"), Some("split:0"), Some("split:x"), Some("splits")] {
            assert_eq!(copy_order(off), None, "{off:?}");
        }
        assert_eq!(copy_order(Some("split")), Some(usize::MAX));
        assert_eq!(copy_order(Some(" split ")), Some(usize::MAX));
        assert_eq!(copy_order(Some("split:256")), Some(256));
        assert_eq!(copy_order(Some("split:65536")), Some(65536));
    }

    #[test]
    fn the_size_query_switch_is_all_programs_or_a_list_of_hashes() {
        assert_eq!(uav_size(None), (false, vec![]));
        assert_eq!(uav_size(Some("")), (false, vec![]));
        assert_eq!(uav_size(Some("0")), (false, vec![]));
        assert_eq!(uav_size(Some("1")), (true, vec![]));
        assert_eq!(uav_size(Some("yes")), (false, vec![]));
        let two = vec!["07f451a14b13fecb".to_owned(), "11eeb27c2d15980d".to_owned()];
        assert_eq!(uav_size(Some("07F451A14B13FECB, 11eeb27c2d15980d")), (false, two));
        // A list with a wrong entry is no list: nothing is turned on.
        assert_eq!(uav_size(Some("07f451a14b13fecb,1")), (false, vec![]));
    }

    #[test]
    fn the_shared_memory_order_is_all_programs_or_a_list_of_hashes() {
        use super::lds_order_of;
        for off in ["", " ", "0"] {
            assert_eq!(lds_order_of(off), Ok((false, vec![])), "{off:?}");
        }
        assert_eq!(lds_order_of("1"), Ok((true, vec![])));
        let two = vec!["fd46520032208bed".to_owned(), "9809b8d965b04935".to_owned()];
        assert_eq!(lds_order_of("FD46520032208BED, 9809b8d965b04935,fd46520032208bed"), Ok((false, two)));
        // A list with a wrong entry turns nothing on, and says which it is.
        assert_eq!(lds_order_of("fd46520032208bed,1"), Err("1".to_owned()));
        assert_eq!(lds_order_of("yes"), Err("yes".to_owned()));
    }

    #[test]
    fn the_whole_wave_lds_list_is_every_program_unless_it_names_some() {
        assert_eq!(whole_wave_lds(None), None);
        assert_eq!(whole_wave_lds(Some("")), None);
        assert_eq!(whole_wave_lds(Some(" ")), None);
        assert_eq!(whole_wave_lds(Some("0")), Some(vec![]));
        let two = vec!["03e3e26783a5799b".to_owned(), "fd8393c7f4e0e3da".to_owned()];
        assert_eq!(whole_wave_lds(Some("03E3E26783A5799B, fd8393c7f4e0e3da")), Some(two));
        // A list with a wrong entry is no list: every program, as unset.
        assert_eq!(whole_wave_lds(Some("03e3e26783a5799b,1")), None);
    }

    #[test]
    fn the_heap_sync_ahead_is_off_unless_asked_and_takes_its_pause() {
        assert_eq!(heap_sync_pause(None), None);
        assert_eq!(heap_sync_pause(Some("")), None);
        assert_eq!(heap_sync_pause(Some("0")), None);
        assert_eq!(heap_sync_pause(Some("1")), Some(8));
        assert_eq!(heap_sync_pause(Some("yes")), Some(8));
        assert_eq!(heap_sync_pause(Some("4")), Some(4));
        assert_eq!(heap_sync_pause(Some("1000")), Some(1000));
    }

    #[test]
    fn the_heap_locks_are_one_and_uncounted_unless_asked() {
        assert_eq!(heap_locks(None), [false, false]);
        assert_eq!(heap_locks(Some("")), [false, false]);
        assert_eq!(heap_locks(Some("0")), [false, false]);
        assert_eq!(heap_locks(Some("count")), [false, true]);
        assert_eq!(heap_locks(Some("1")), [true, true]);
        assert_eq!(heap_locks(Some("yes")), [true, true]);
    }

    #[test]
    fn a_heap_sync_has_one_thread_unless_asked_and_the_locks_are_split() {
        for value in [None, Some(""), Some("0"), Some("1"), Some("yes"), Some("-3")] {
            assert_eq!(heap_sync_threads(value, true, 8), 1, "{value:?}");
        }
        assert_eq!(heap_sync_threads(Some("2"), true, 8), 2);
        assert_eq!(heap_sync_threads(Some(" 4 "), true, 8), 4);
        assert_eq!(heap_sync_threads(Some("64"), true, 8), 8);
        for value in [None, Some("1"), Some("4"), Some("64")] {
            assert_eq!(heap_sync_threads(value, false, 8), 1, "{value:?} without the split locks");
        }
    }

    #[test]
    fn the_quick_sync_switch_names_its_parts() {
        for default in [false, true] {
            assert_eq!(quick(Some("0"), default), [false, false]);
            assert_eq!(quick(Some("maps"), default), [true, false]);
            assert_eq!(quick(Some("views"), default), [false, true]);
            assert_eq!(quick(Some("1"), default), [true, true]);
            assert_eq!(quick(None, default), [default, default]);
            assert_eq!(quick(Some("both"), default), [default, default]);
        }
    }

    #[test]
    fn a_switch_is_off_at_0_on_at_1_and_else_the_default() {
        for default in [false, true] {
            assert!(!setting(Some("0"), default));
            assert!(setting(Some("1"), default));
            assert_eq!(setting(None, default), default);
            assert_eq!(setting(Some(""), default), default);
            assert_eq!(setting(Some("yes"), default), default);
        }
    }

    #[test]
    fn the_lock_writers_switch_has_three_states() {
        for default in [false, true] {
            assert_eq!(writers(Some("0"), default), [false, false]);
            assert_eq!(writers(Some("helpers"), default), [true, false]);
            assert_eq!(writers(Some("1"), default), [true, true]);
            assert_eq!(writers(None, default), [default, default]);
            assert_eq!(writers(Some("keys"), default), [default, default]);
        }
    }

    /// Every combination of the settings is a key of its own; all off is
    /// the key without them; early depth alone is what it was before the
    /// lock settings came, the three of them without the LDS order what
    /// they were before it came, and all four without the exchange what
    /// they were before that came; and every key without the walk is what
    /// it was before the walk came.
    #[test]
    fn each_combination_of_settings_has_cache_entries_of_its_own() {
        let build = [7u8; 32];
        assert_eq!(
            key(&build, false, [false, false], false, false, false, false),
            build
        );
        let of = |build: &[u8; 32], n: u8| {
            key(
                build,
                n & 1 != 0,
                [n & 2 != 0, n & 4 != 0],
                n & 8 != 0,
                n & 16 != 0,
                n & 32 != 0,
                n & 64 != 0,
            )
        };
        let mut keys = std::collections::HashSet::new();
        for n in 0..128u8 {
            let k = of(&build, n);
            assert_eq!(k, of(&build, n));
            keys.insert(k);
            // Over another build (other settings, another translator).
            assert!(n == 0 || k != of(&[8u8; 32], n));
        }
        assert_eq!(keys.len(), 128);
        // The exchange and the level-0 size query, as before the walk.
        let mut two = blake3::Hasher::new();
        two.update(&build);
        two.update(b"halves exchange");
        two.update(b"uav size level 0");
        assert_eq!(of(&build, 48), *two.finalize().as_bytes());
        two = blake3::Hasher::new();
        two.update(&build);
        two.update(b"halves exchange");
        two.update(b"halves walk");
        assert_eq!(of(&build, 80), *two.finalize().as_bytes());
        let mut early = blake3::Hasher::new();
        early.update(&build);
        early.update(b"early depth");
        assert_eq!(
            key(&build, true, [false, false], false, false, false, false),
            *early.finalize().as_bytes()
        );
        let mut four = blake3::Hasher::new();
        four.update(&build);
        four.update(b"early depth");
        four.update(b"atomic lock helpers");
        four.update(b"atomic lock keys");
        four.update(b"lds order");
        assert_eq!(of(&build, 15), *four.finalize().as_bytes());
        let mut three = blake3::Hasher::new();
        three.update(&build);
        three.update(b"early depth");
        three.update(b"atomic lock helpers");
        three.update(b"atomic lock keys");
        assert_eq!(of(&build, 7), *three.finalize().as_bytes());
    }
}

#[cfg(test)]
mod tour_tests {
    use super::tour_list;

    #[test]
    fn cull_cut_recognizes_the_title_program_independently_of_translation() {
        assert!(super::meshlet_cull("4fb416369fc50b6e"));
        assert!(!super::meshlet_cull("907007b43643644a"));
        assert!(!super::meshlet_cull("4fb416369fc50b6"));
    }

    #[test]
    fn stops_name_programs_by_hash_and_leave_words_to_the_bridge() {
        let list = tour_list("9453de2c1f865e27+D52C2286C6B43156,ambient,5cf00dc39042edaf+short,,9453de2c1f865e27");
        assert_eq!(
            list,
            [
                ("9453de2c1f865e27".to_owned(), 2),
                ("d52c2286c6b43156".to_owned(), 2),
                ("5cf00dc39042edaf".to_owned(), 8),
                ("9453de2c1f865e27".to_owned(), 32),
            ]
        );
        assert!(tour_list("").is_empty());
        // Seven stops at most: the bridge has eight places, the first with everything as it is.
        assert_eq!(tour_list(&["9453de2c1f865e27"; 9].join(",")).last().unwrap().1, 1 << 7);
    }
}

#[cfg(test)]
mod dispatch_skip_tests {
    use super::{COUNTER_CLEARS, INTERIM_EXTRA, LIGHTING_PROFILE, RESTORED_065, RETIRED_LIGHTING, dispatch_skip_list, nobounds};

    #[test]
    fn the_packaged_lighting_list_is_the_complete_upstream_set() {
        let mut exports = include_str!("../../../tools/macos/zver-r7.sh")
            .lines()
            .filter_map(|s| s.strip_prefix("export VICTORY_METAL_SKIP_DISPATCH="));
        let profile = exports.next().expect("missing lighting profile");
        assert!(exports.next().is_none());
        assert_eq!(profile, LIGHTING_PROFILE);
        let active = dispatch_skip_list(profile).unwrap();
        assert_eq!(active.len(), 32);
        assert_eq!(active.join(","), profile);
        assert!(!active.iter().any(|id| id == RESTORED_065));
    }

    #[test]
    fn a_saved_r7_profile_restores_the_new_dispatch_but_custom_lists_keep_it() {
        let old = format!("{LIGHTING_PROFILE},{RESTORED_065}");
        let mut programs = nobounds(&old).unwrap();
        assert_eq!(programs.len(), 33);
        programs.sort_unstable();
        let saved = programs.join(",");
        let duplicate = format!("{}, {RESTORED_065} ", saved.to_ascii_uppercase());
        assert_eq!(dispatch_skip_list(&duplicate).unwrap().join(","), LIGHTING_PROFILE);

        // Do not silently shorten explicit lists, even a 33-program set
        // with just one changed name or an old preset with a custom addition.
        for custom in [
            RESTORED_065.to_owned(),
            saved.replacen("0b66319d2ec8ee68", "1234567890abcdef", 1),
            format!("{saved},1234567890abcdef"),
        ] {
            assert_eq!(dispatch_skip_list(&custom).unwrap().join(","), custom);
        }
    }

    #[test]
    fn an_inherited_profile_keeps_only_current_and_custom_skips() {
        let old = format!("{LIGHTING_PROFILE},{RESTORED_065},{RETIRED_LIGHTING},{}", COUNTER_CLEARS.join(","));
        let mut programs = nobounds(&old).unwrap();
        assert_eq!(programs.len(), 61);
        programs.sort_unstable();
        let inherited = programs.join(",");
        assert_eq!(dispatch_skip_list(&inherited).unwrap().join(","), LIGHTING_PROFILE);

        let extra = "1234567890abcdef";
        let mixed = format!(" {extra} , {}  , {extra} ", inherited.to_ascii_uppercase());
        assert_eq!(dispatch_skip_list(&mixed).unwrap().join(","), format!("{extra},{LIGHTING_PROFILE}"));

        // The same size with a missing profile entry is a custom list.
        let custom = inherited.replacen("0b66319d2ec8ee68", extra, 1);
        let keep = dispatch_skip_list(&custom).unwrap();
        assert_eq!(keep.len(), 59);
        assert!(keep.iter().any(|id| id == "00e6aef268b1ef81"));
    }

    #[test]
    fn old_profiles_missing_one_or_both_clears_restore_glass_but_leave_custom_sets_alone() {
        for extra in [INTERIM_EXTRA, RETIRED_LIGHTING] {
            let old = format!("{LIGHTING_PROFILE},{RESTORED_065},{extra}");
            let mut entries = nobounds(&old).unwrap();
            entries.reverse();
            let reversed = entries.join(",");
            for clear in ["", COUNTER_CLEARS[0], COUNTER_CLEARS[1]] {
                let mut input = reversed.clone();
                if !clear.is_empty() {
                    input.push(',');
                    input.push_str(clear);
                }
                assert_eq!(dispatch_skip_list(&input).unwrap(), LIGHTING_PROFILE.split(',').rev().collect::<Vec<_>>());
            }
            let custom = format!("{reversed},1234567890abcdef");
            assert_eq!(dispatch_skip_list(&custom).unwrap().len(), entries.len() + 1);
        }
    }

    #[test]
    fn counter_clears_always_run_and_malformed_lists_are_rejected() {
        let custom = " DA2FDFF4709C3189 , 00E6AEF268B1EF81 , b0dacb40e18deaeb , da2fdff4709c3189  ";
        assert_eq!(dispatch_skip_list(custom).unwrap(), ["00e6aef268b1ef81"]);
        assert!(dispatch_skip_list(&COUNTER_CLEARS.join(",")).unwrap().is_empty());
        assert!(dispatch_skip_list("da2fdff4709c3189,broken").is_err());
    }
}

#[cfg(test)]
mod nobounds_tests {
    use super::{Bounds, bounds_by, nobounds};

    /// Without `VICTORY_METAL_NOBOUNDS_ALL` (and in a run of its halves) a
    /// listed program has both pipelines, the others their checks; with it the
    /// programs it takes have the unchecked one alone, one kept its checks.
    #[test]
    fn each_program_is_built_for_what_runs_it() {
        for (listed, all, want) in [
            (false, None, Bounds::Checked),
            (true, None, Bounds::Both),
            (false, Some(true), Bounds::Unchecked),
            (true, Some(true), Bounds::Unchecked),
            (false, Some(false), Bounds::Checked),
            (true, Some(false), Bounds::Checked),
        ] {
            assert_eq!(bounds_by(listed, all), want, "listed {listed}, all {all:?}");
        }
    }

    /// `VICTORY_METAL_NOBOUNDS`: a list of hashes, each once; anything else
    /// in it and nobody is listed.
    #[test]
    fn the_nobounds_list_is_whole_or_none() {
        let (a, b) = ("922e1d0ee1e19a85", "be6ce5d849d51127");
        assert_eq!(nobounds(""), Ok(vec![]));
        assert_eq!(nobounds(" 922E1D0EE1E19A85 ,be6ce5d849d51127,922e1d0ee1e19a85"), Ok(vec![a.into(), b.into()]));
        for bad in ["1", "0", "922e1d0ee1e19a85,", "922e1d0ee1e19a85,be6c", "922e1d0ee1e19a8g", "922e1d0ee1e19a85 be6ce5d849d51127"] {
            assert!(nobounds(bad).is_err(), "{bad:?}");
        }
    }
}
