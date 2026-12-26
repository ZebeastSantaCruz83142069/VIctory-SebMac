//! A bounded equivalent of VirtualQuery for the Wine fallback on streamed reads.
//! The usual query can walk a multi-gigabyte view under Wine's virtual_mutex.
//! Our Wine can return a prefix of that region instead. The caller must always
//! loop to the end of the request, even when every prefix is writable.

use std::ffi::c_void;
use std::sync::OnceLock;
use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryVirtualMemory(
        process: *mut c_void,
        address: *const c_void,
        class: u32,
        out: *mut c_void,
        length: usize,
        returned: *mut usize,
    ) -> i32;
}

fn bounded(at: usize, info: &mut MEMORY_BASIC_INFORMATION) -> bool {
    // tools/macos/patches/ntdll-storage-region.patch. Same structure and
    // protection rules as MemoryBasicInformation, current process only.
    const REGION: u32 = 0x56494301;
    let mut got = 0;
    let size = size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: -1 is the current process. This is a query, even if the
    // supplied address is unmapped. Both output buffers live for the call.
    let status = unsafe {
        NtQueryVirtualMemory(
            -1isize as *mut c_void,
            at as *const c_void,
            REGION,
            std::ptr::from_mut(info).cast(),
            size,
            &mut got,
        )
    };
    status == 0 && got == size
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !std::env::var_os("VICTORY_DSTORAGE_LIMIT").is_some_and(|v| v == "1") {
            return false;
        }
        // Probe once. An older runtime or a different Wine can always use
        // the regular Windows query. No mapping information is cached.
        let page = 0u8;
        let at = std::ptr::from_ref(&page) as usize;
        // SAFETY: MEMORY_BASIC_INFORMATION contains only integers and raw pointers.
        let mut info = unsafe { std::mem::zeroed() };
        let supported = bounded(at, &mut info)
            && (info.BaseAddress as usize) <= at
            && at - (info.BaseAddress as usize) < info.RegionSize
            && info.RegionSize <= 1 << 20;
        tracing::info!(
            supported,
            "dstorage: bounded Wine queries (VICTORY_DSTORAGE_LIMIT)"
        );
        supported
    })
}

pub(super) fn region(at: usize, info: &mut MEMORY_BASIC_INFORMATION) -> bool {
    if enabled() && bounded(at, info) {
        return true;
    }
    // SAFETY: VirtualQuery writes only the supplied output buffer.
    unsafe {
        VirtualQuery(
            at as *const c_void,
            info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        ) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_GUARD, PAGE_READONLY,
        PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
    };

    const MIB: usize = 1 << 20;

    #[test]
    fn destination_walk_checks_past_the_first_megabyte() {
        use super::super::{Destination, queried_state};
        // SAFETY: the mappings changed and released here belong to this test.
        unsafe {
            let base = VirtualAlloc(
                std::ptr::null(),
                3 * MIB,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            );
            assert!(!base.is_null());
            let start = base as usize + 13;
            assert!(matches!(
                queried_state(start, 2 * MIB),
                Destination::Writable
            ));
            let pos = base as usize + MIB + (64 << 10);
            let mut old = 0;
            assert_ne!(
                VirtualProtect(pos as *const c_void, 4096, PAGE_READONLY, &mut old),
                0
            );
            assert!(matches!(
                queried_state(start, pos - start),
                Destination::Writable
            ));
            assert!(
                matches!(queried_state(start, pos - start + 1), Destination::ReadOnly(v)
                if v == [(pos, 1, PAGE_READONLY)])
            );
            assert_ne!(
                VirtualProtect(
                    pos as *const c_void,
                    4096,
                    PAGE_READWRITE | PAGE_GUARD,
                    &mut old
                ),
                0
            );
            assert!(
                matches!(queried_state(start, 2 * MIB), Destination::ReadOnly(v)
                if v.len() == 1 && v[0].0 == pos && v[0].2 & PAGE_GUARD != 0)
            );
            assert_ne!(
                VirtualFree(
                    (base as usize + 2 * MIB) as *mut c_void,
                    65536,
                    MEM_DECOMMIT
                ),
                0
            );
            assert!(matches!(
                queried_state(start, 2 * MIB),
                Destination::Missing
            ));
            assert_ne!(VirtualFree(base, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    #[ignore = "requires the packaged Wine with ntdll-storage-region.patch"]
    fn bounded_query_matches_the_start_of_each_windows_region() {
        // SAFETY: the mappings changed and released here belong to this test.
        unsafe {
            let base = VirtualAlloc(
                std::ptr::null(),
                3 * MIB,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            );
            assert!(!base.is_null());
            let mut old = 0;
            assert_ne!(
                VirtualProtect(base.add(2 * MIB), 65536, PAGE_READONLY, &mut old),
                0
            );
            for offset in (0..3 * MIB).step_by(4096) {
                let at = base.add(offset + 9);
                let mut whole: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
                let mut part = std::mem::zeroed();
                let len = size_of::<MEMORY_BASIC_INFORMATION>();
                assert_eq!(VirtualQuery(at, &mut whole, len), len);
                assert!(bounded(at as usize, &mut part));
                assert_eq!(whole.AllocationBase, part.AllocationBase);
                assert_eq!(whole.BaseAddress, part.BaseAddress);
                assert_eq!(whole.RegionSize.min(MIB), part.RegionSize);
                assert_eq!(whole.State, part.State);
                assert_eq!(whole.Protect, part.Protect);
                assert_eq!(whole.Type, part.Type);
            }
            assert_ne!(VirtualFree(base, 0, MEM_RELEASE), 0);
        }
    }
}
