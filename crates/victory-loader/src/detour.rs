//! A title function replaced whole by one of ours.
//!
//! ```text
//! function:  jmp relay              ; E9 rel32, over its first instructions
//! relay:     jmp [rip+0]; <hook>    ; FF 25 00000000, imm64
//! ```
//!
//! The relay lies in a page of ours within reach of a 32-bit jump of the
//! function (as the TLS thunks do, `crate::tls`); the hook may lie anywhere.
//! The function's first bytes are named by the caller and compared with the
//! image before anything is written, so another build is refused and not
//! broken.
//!
//! `replace` and `reach` of the WinMac port (525a124, GPL-3.0,
//! crates/winmac-loader/src/detour.rs), without its detours, which keep the
//! original callable.

use std::sync::Mutex;

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// `jmp [rip+0]`, followed by the address.
const JUMP: [u8; 6] = [0xFF, 0x25, 0, 0, 0, 0];
const JUMP_LEN: usize = JUMP.len() + 8;
/// The most bytes of a function that are compared and written over: a
/// five-byte jump can end inside an instruction of up to fifteen.
const MAX_ENTRY: usize = 19;
/// One relay's room in a page.
const SLOT: usize = JUMP_LEN.next_multiple_of(16);
const PAGE: usize = 0x1000;
/// How far from a function a page of an earlier relay may lie to serve it
/// too. A new page lies within 1 GiB (`crate::tls::near_image`), and a 32-bit
/// displacement reaches 2 GiB.
const REACH: usize = 0x6000_0000;

/// Our pages and how much of each is used.
static PAGES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

#[derive(Debug, thiserror::Error)]
pub enum DetourError {
    #[error("a replacement names 5 to {MAX_ENTRY} bytes of the function, not {0}")]
    Length(usize),
    #[error("the code at {0:#x} is not the code the replacement was written for")]
    OtherCode(usize),
    #[error("no free page near {0:#x}")]
    NoRoom(usize),
    #[error("{0:#x} is out of reach of a 32-bit displacement")]
    Reach(usize),
    #[error("the code at {0:#x} cannot be made writable")]
    Protect(usize),
}

/// The 32-bit displacement that takes a five-byte jump or call at `target`
/// to `hook`: to the hook itself where it is in reach, else to a relay
/// (`jmp [rip+0]; <hook>`) in a page of ours near `target`.
fn reach(target: usize, hook: usize) -> Result<i32, DetourError> {
    let aim = |to: usize| i32::try_from(to as i64 - (target + 5) as i64).ok();
    if let Some(jump) = aim(hook) {
        return Ok(jump);
    }
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let serves = |&(page, used): &(usize, usize)| page.abs_diff(target) <= REACH && used + SLOT <= PAGE;
    let index = match pages.iter().position(serves) {
        Some(index) => index,
        None => {
            let page = crate::tls::near_image(target, 0, PAGE).map_err(|_| DetourError::NoRoom(target))?;
            pages.push((page as usize, 0));
            pages.len() - 1
        }
    };
    let (page, used) = pages[index];
    let relay = page + used;
    let jump = aim(relay).ok_or(DetourError::Reach(relay))?;
    let mut code = Vec::with_capacity(JUMP_LEN);
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&(hook as u64).to_le_bytes());
    // SAFETY: our page, executable whenever a detour in it can run.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err(DetourError::Protect(page));
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), relay as *mut u8, code.len());
        VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), relay as *const _, code.len());
    }
    pages[index].1 = used + SLOT;
    Ok(jump)
}

/// Puts `hook` in place of the function at `target` for good: the
/// function's entry jumps to the hook (directly, or through a relay in a
/// page of ours when the hook is out of a 32-bit jump's reach) and nothing
/// that can run the function as it was is kept. `entry` names the
/// function's first bytes, compared with the image before anything is
/// written, so another build is refused and not broken. On an error the
/// function is as it was.
///
/// The bytes the jump covers are never run again, so they
/// may hold a relative call or branch, or a RIP-relative operand. What
/// is still required: `entry` is whole instructions of five bytes or more
/// (the jump's five, with traps over the rest of the last), no thread is
/// inside them while they are written, and the function is at least as long
/// as the jump.
///
/// # Safety
/// `target` is the start of a function in mapped code, at least five bytes
/// long, whose first bytes are `entry`; `hook` has the function's signature
/// and does all the function did that its callers rely on, and lives as long
/// as the process; no thread is executing those bytes (replacements go in
/// before the title runs).
pub unsafe fn replace(target: usize, entry: &[u8], hook: usize) -> Result<(), DetourError> {
    let len = entry.len();
    if !(5..=MAX_ENTRY).contains(&len) {
        return Err(DetourError::Length(len));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, len) } != entry {
        return Err(DetourError::OtherCode(target));
    }
    let jump = reach(target, hook)?;
    // SAFETY: the function's first bytes, by contract, made writable for the
    // jump and given their protection back.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(target as *const _, len, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err(DetourError::Protect(target));
        }
        let bytes = std::slice::from_raw_parts_mut(target as *mut u8, len);
        bytes[0] = 0xE9;
        bytes[1..5].copy_from_slice(&jump.to_le_bytes());
        bytes[5..].fill(0xCC);
        VirtualProtect(target as *const _, len, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), target as *const _, len);
    }
    tracing::trace!(
        target = format_args!("{target:#x}"),
        hook = format_args!("{hook:#x}"),
        "replacement: placed"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A function of ours in a fresh executable page: `mov eax, <value>; ret`.
    fn function(value: u32) -> usize {
        let page = crate::tls::near_image(function as *const () as usize, 0, PAGE).unwrap();
        let mut code = vec![0xB8];
        code.extend_from_slice(&value.to_le_bytes());
        code.push(0xC3);
        // SAFETY: a page of ours, written and then made executable.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
            let mut old = 0u32;
            assert_ne!(VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut old), 0);
            FlushInstructionCache(GetCurrentProcess(), page as *const _, code.len());
        }
        page as usize
    }

    fn call(at: usize) -> u32 {
        // SAFETY: `at` is one of this module's functions or hooks.
        let f: extern "system" fn() -> u32 = unsafe { std::mem::transmute(at) };
        f()
    }

    extern "system" fn nine() -> u32 {
        9
    }

    #[test]
    fn a_replacement_takes_the_function_for_good() {
        let target = function(5);
        // SAFETY: the five bytes are the whole `mov`, and nothing runs them now.
        unsafe { replace(target, &[0xB8, 5, 0, 0, 0], nine as *const () as usize) }.unwrap();
        assert_eq!(call(target), 9);
    }

    #[test]
    fn other_code_is_refused_and_left_as_it_was() {
        let target = function(7);
        // SAFETY: mapped code of ours; the bytes named are not the ones there.
        let refused = unsafe { replace(target, &[0xB8, 8, 0, 0, 0], nine as *const () as usize) };
        assert!(matches!(refused, Err(DetourError::OtherCode(at)) if at == target));
        // SAFETY: as above.
        let short = unsafe { replace(target, &[0xB8, 7, 0, 0], nine as *const () as usize) };
        assert!(matches!(short, Err(DetourError::Length(4))));
        assert_eq!(call(target), 7);
    }
}
