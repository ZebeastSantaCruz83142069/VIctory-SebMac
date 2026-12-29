//! mac: the calls into `victory_metal.so`, the unix side of the Metal
//! backend (built with the stub DLL by tools/macos/metal-bridge.sh).
//!
//! Wine loads the stub `victory_metal.dll` as a builtin DLL and binds the
//! library to it, when the library's folder is on `WINEDLLPATH`. The stub
//! has to be found first: by its full path in `VICTORY_METAL_DLL`, else
//! beside victory.exe (Wine does not search `WINEDLLPATH` for a builtin it
//! is asked for by name). `NtQueryVirtualMemory` with class 1000 gives the
//! library's handle, and ntdll's `__wine_unix_call(handle, code, args)`
//! runs entry `code` of its `__wine_unix_call_funcs` with `args`.
//!
//! The argument structs below hold only 64-bit words and byte arrays, so
//! Win64 and SysV lay them out alike. They must match the library's; [`ABI`]
//! is checked at [`Call::Init`].

use std::ffi::c_void;

use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

/// The library's version of the entries, structs and stream commands;
/// raised with any change (tools/macos/metal-bridge.sh has the same).
pub(crate) const ABI: u64 = 65;

/// The bridge supplies its own wire coverage fragment program.
pub(crate) const WIRE_OVERLAY: u64 = 1 << 34;

/// The library's entries, by their index in `__wine_unix_call_funcs`.
#[derive(Clone, Copy, Debug)]
#[repr(u32)]
pub(crate) enum Call {
    Init = 0,
    Nop = 1,
    Layer = 2,
    Present = 3,
    Wrap = 4,
    Release = 5,
    Pipeline = 6,
    Submit = 7,
    Wait = 8,
    Texture = 9,
    Sampler = 10,
    #[cfg(all(test, victory_dxc_metal))]
    Region = 11,
    Graphics = 12,
    Depth = 13,
    View = 14,
    BufferView = 15,
    NewBuffer = 16,
    Promote = 17,
    MachMatch = 18,
    MachLook = 19,
    MachName = 20,
    MachPoll = 21,
    ThreadCpu = 22,
    #[cfg(test)]
    SkipTest = 23,
    /// mac (`VICTORY_EXIT_BY_HOST=1`; ABI 47): the process ends in the library, by the system's own call.
    ProcessExit = 24,
    /// mac (`VICTORY_BUILDING_HOLDER_FIRST=1`; ABI 48): the calling thread's place among the others, without Wine's server.
    ThreadRank = 25,
    /// mac (`VICTORY_THREAD_PRIORITY=record_fixed`; ABI 49): [`ThreadLevel`].
    ThreadLevel = 26,
    /// mac (`VICTORY_DSTORAGE_CHECK`; ABI 50): [`MemoryWritable`].
    MemoryWritable = 27,
    /// SebMac ABI 65. Check the two wire resolve kernels before replacing a scene draw.
    RainReady = 28,
    SmallPassReady = 29,
}

/// `memory_writable` (`VICTORY_DSTORAGE_CHECK`): whether `len` bytes from
/// `at` can be written, as the kernel has it. `answer` 1: yes; 0: some page
/// is not mapped or not writable; 2: mapped by something other than Wine
/// (`tag`), so Wine must be asked.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct MemoryWritable {
    pub(crate) at: u64,
    pub(crate) len: u64,
    pub(crate) answer: u64,
    pub(crate) tag: u64,
}

/// `thread_level` (`VICTORY_THREAD_PRIORITY=record_fixed`): `how` 0 gives
/// the calling thread's Mach port with a right of its own, 1 sets the
/// thread of `port` to 10 over normal not timeshared, 2 to 9 over normal
/// timeshared, 3 nothing, 4 gives the port back. Out but for 4: its priority
/// as macOS has it, base and current, each plus 1 (0: not known), and the
/// first refusal.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct ThreadLevel {
    pub(crate) port: u64,
    pub(crate) how: u64,
    pub(crate) base: u64,
    pub(crate) current: u64,
    pub(crate) error: u64,
}

/// Tests (`VICTORY_METAL_SKIP_DISPATCH`, the bridge's `skip_has`): `op` 0
/// lists `handle` among the pipelines whose dispatches are left out, 1 lets
/// it go, 2 neither; out, whether the table read without the lock (`fast`)
/// and the list walked under it (`listed`) hold it, and the list's count.
#[cfg(test)]
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct SkipTestArgs {
    pub(crate) op: u64,
    pub(crate) handle: u64,
    pub(crate) fast: u64,
    pub(crate) listed: u64,
    pub(crate) n: u64,
}

/// `mach_poll`: for `count` ports at `ports`, each one's Mach run state and
/// CPU time (ns) into `out` as pairs, nothing stopped.
#[repr(C)]
#[derive(Default, Debug)]
pub(crate) struct MachPollArgs {
    pub(crate) ports: u64,
    pub(crate) count: u64,
    pub(crate) out: u64,
    pub(crate) ok: u64,
}

/// mac: a PE thread the profiler wants paired with its Mach thread
/// (`mach_match`): its TEB and stack in; its port, Mach priority and how it
/// was paired out (1: its TSD holds the TEB at 0x30, as gs:0x30; 2: its
/// stack pointer was inside the PE stack).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct MachWant {
    pub(crate) teb: u64,
    pub(crate) low: u64,
    pub(crate) high: u64,
    pub(crate) port: u64,
    pub(crate) priority: u64,
    pub(crate) how: u64,
}

/// `mach_match`: `wants` points at `count` [`MachWant`]s.
#[repr(C)]
#[derive(Default, Debug)]
pub(crate) struct MachMatchArgs {
    pub(crate) wants: u64,
    pub(crate) count: u64,
    pub(crate) matched: u64,
    pub(crate) threads: u64,
    pub(crate) ok: u64,
}

/// `mach_look`: one look at a thread stopped through Mach. Registers in
/// macOS order (rax rbx rcx rdx rdi rsi rbp rsp r8-r15 rip rflags); `user`
/// is the context to walk (the thread's own, or the PE one `found` on the
/// stack it is on: 1 a signal context, 2 Wine's system call frame), its PE
/// stack copied to `copy + offset` (`got` bytes).
#[repr(C)]
#[derive(Default, Debug)]
pub(crate) struct MachLookArgs {
    pub(crate) port: u64,
    pub(crate) low: u64,
    pub(crate) high: u64,
    pub(crate) copy: u64,
    pub(crate) room: u64,
    pub(crate) ranges: u64,
    pub(crate) nranges: u64,
    pub(crate) ok: u64,
    pub(crate) kr: u64,
    pub(crate) run_state: u64,
    pub(crate) user_ns: u64,
    pub(crate) system_ns: u64,
    pub(crate) priority: u64,
    pub(crate) regs: [u64; 18],
    pub(crate) found: u64,
    pub(crate) user: [u64; 18],
    pub(crate) got: u64,
    pub(crate) offset: u64,
    pub(crate) held_ns: u64,
    /// Off the PE stack: the word at the stack pointer (a leaf's return
    /// address, as a system call's stub), then the return addresses of the
    /// frame pointers' chain; 0 past what was found.
    pub(crate) unix_ret: [u64; 8],
}

/// `mach_name`: the image and symbol `dladdr` gives for an address of the
/// unix side.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct MachNameArgs {
    pub(crate) at: u64,
    pub(crate) ok: u64,
    pub(crate) offset: u64,
    pub(crate) image: [u8; 64],
    pub(crate) symbol: [u8; 128],
}

/// A texture promoted to one of the same shape with more usage
/// (`promote_texture`): `pairs` points at `count` pairs of handles (old,
/// new), the texture's own and each of its views'.
#[repr(C)]
pub(crate) struct PromoteArgs {
    pub(crate) old: u64,
    pub(crate) neu: u64,
    pub(crate) pairs: u64,
    pub(crate) count: u64,
    pub(crate) ok: u64,
    pub(crate) serial: u64,
    pub(crate) err: [u8; 128],
}

/// A shared, untracked Metal buffer (`make_buffer`).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct NewBufferArgs {
    pub(crate) len: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) gpu: u64,
    pub(crate) cpu: u64,
}

/// A typed buffer view: a texture buffer over a buffer (`make_buffer_view`).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct BufferViewArgs {
    pub(crate) buffer: u64,
    pub(crate) offset: u64,
    pub(crate) width: u64,
    pub(crate) format: u64,
    pub(crate) bytes_per_texel: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) resource_id: u64,
}

/// A texture view: format, `MTLTextureType`, levels and slices, and a
/// swizzle (`MTLTextureSwizzle` per channel in bytes 0-3; 0: identity).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct ViewArgs {
    pub(crate) texture: u64,
    pub(crate) format: u64,
    pub(crate) kind: u64,
    pub(crate) level: u64,
    pub(crate) levels: u64,
    pub(crate) slice: u64,
    pub(crate) slices: u64,
    pub(crate) swizzle: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) resource_id: u64,
}

#[repr(C)]
pub(crate) struct InitArgs {
    pub(crate) abi: u64,
    pub(crate) ok: u64,
    /// PE words the library writes: the last serial finished, and the count
    /// of command buffers that ended in an error.
    pub(crate) completion: u64,
    pub(crate) errors: u64,
    /// A PE word the library adds each command buffer's GPU time to (ns).
    pub(crate) gpu_ns: u64,
    pub(crate) max_buffer: u64,
    pub(crate) working_set: u64,
    pub(crate) unified: u64,
    pub(crate) max_samplers: u64,
    pub(crate) name: [u8; 64],
    pub(crate) err: [u8; 128],
    /// Six process-lifetime atomic u64s: selection, what became of the pictures (ABI 54: two low bits), race
    /// sequence and three data words. Camera and availability fit in two unused selection bits (ABI 53).
    /// Append after the error buffer so even an old caller can read a mismatch.
    pub(crate) mod_menu: u64,
}

const _: () = {
    assert!(std::mem::offset_of!(InitArgs, mod_menu) == 264);
    assert!(std::mem::size_of::<InitArgs>() == 272);
};

#[repr(C)]
pub(crate) struct LayerArgs {
    pub(crate) hwnd: u64,
    pub(crate) ok: u64,
    pub(crate) width: u64,
    pub(crate) height: u64,
    pub(crate) err: [u8; 128],
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct PresentArgs {
    pub(crate) frame: u64,
    pub(crate) refit: u64,
    /// A texture handle to show, or 0 for the placeholder clear.
    pub(crate) texture: u64,
    /// A texture blended over it by its alpha, or 0.
    pub(crate) overlay: u64,
    pub(crate) ok: u64,
    pub(crate) width: u64,
    pub(crate) height: u64,
    pub(crate) cpu_ns: u64,
    pub(crate) waited_ns: u64,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct WrapArgs {
    pub(crate) va: u64,
    pub(crate) len: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) gpu: u64,
}

#[repr(C)]
pub(crate) struct ReleaseArgs {
    pub(crate) handle: u64,
}

#[repr(C)]
pub(crate) struct PipelineArgs {
    /// 0: compute.
    pub(crate) kind: u64,
    pub(crate) dxil: u64,
    pub(crate) len: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) threads: [u64; 3],
    pub(crate) convert_us: u64,
    pub(crate) build_us: u64,
    pub(crate) err: [u8; 256],
}

/// A render pipeline: `kind` 1, vertex and fragment programs; 2, mesh and
/// fragment. Formats are `MTLPixelFormat` values; each `blend` word packs
/// one target (see [`blend_word`]); `topology` is a vertex pipeline's
/// `MTLPrimitiveTopologyClass`. `threads` returns a mesh program's group size.
/// One vertex input of an input layout (`graphics_args.input`): the
/// converter's name for it (semantic in lower case, then its index),
/// `MTLVertexFormat`, byte offset, the title's slot, per instance, step rate.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct VertexInput {
    pub(crate) name: [u8; 40],
    pub(crate) format: u64,
    pub(crate) offset: u64,
    pub(crate) slot: u64,
    pub(crate) instanced: u64,
    pub(crate) step_rate: u64,
}

impl Default for VertexInput {
    fn default() -> Self {
        VertexInput { name: [0; 40], format: 0, offset: 0, slot: 0, instanced: 0, step_rate: 0 }
    }
}

#[repr(C)]
pub(crate) struct GraphicsArgs {
    pub(crate) kind: u64,
    pub(crate) first: u64,
    pub(crate) first_len: u64,
    pub(crate) geometry: u64,
    pub(crate) geometry_len: u64,
    pub(crate) fragment: u64,
    pub(crate) fragment_len: u64,
    pub(crate) colors: [u64; 8],
    pub(crate) depth: u64,
    pub(crate) stencil: u64,
    pub(crate) samples: u64,
    pub(crate) alpha_to_coverage: u64,
    pub(crate) topology: u64,
    pub(crate) blend: [u64; 8],
    pub(crate) inputs: u64,
    pub(crate) input: [VertexInput; 16],
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) threads: [u64; 3],
    pub(crate) convert_us: u64,
    pub(crate) build_us: u64,
    pub(crate) err: [u8; 256],
}

/// One render target's blend state as the library reads it: enabled,
/// source, destination and operation for colour, then for alpha
/// (`MTLBlendFactor`, `MTLBlendOperation`), and the `MTLColorWriteMask`.
pub(crate) fn blend_word(enabled: bool, color: [u64; 3], alpha: [u64; 3], mask: u64) -> u64 {
    u64::from(enabled)
        | color[0] << 1
        | color[1] << 6
        | color[2] << 11
        | alpha[0] << 14
        | alpha[1] << 19
        | alpha[2] << 24
        | (mask & 15) << 27
}

/// A depth-stencil state: `MTLCompareFunction` values; per face (front,
/// back) the `MTLStencilOperation`s for stencil fail, depth fail and pass,
/// and the stencil compare.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct DepthArgs {
    pub(crate) compare: u64,
    pub(crate) write: u64,
    pub(crate) stencil: u64,
    pub(crate) front: [u64; 4],
    pub(crate) back: [u64; 4],
    pub(crate) read_mask: u64,
    pub(crate) write_mask: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct SubmitArgs {
    pub(crate) stream: u64,
    pub(crate) words: u64,
    pub(crate) ok: u64,
    pub(crate) serial: u64,
    pub(crate) bad: u64,
    /// Nanoseconds before this call the title's submission began and was
    /// queued for the thread that makes it; 0: not known.
    pub(crate) prepared_ago: u64,
    pub(crate) queued_ago: u64,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct WaitArgs {
    pub(crate) serial: u64,
    pub(crate) timeout_ms: u64,
    pub(crate) done: u64,
}

/// `MTLTextureType`, `MTLPixelFormat`, `MTLTextureUsage` and `MTLStorageMode`
/// values as the library passes them on.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct TextureArgs {
    pub(crate) kind: u64,
    pub(crate) format: u64,
    pub(crate) width: u64,
    pub(crate) height: u64,
    pub(crate) depth: u64,
    pub(crate) layers: u64,
    pub(crate) levels: u64,
    pub(crate) samples: u64,
    pub(crate) usage: u64,
    pub(crate) storage: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) resource_id: u64,
}

/// `MTLSamplerMinMagFilter`, `MTLSamplerMipFilter`, `MTLSamplerAddressMode`,
/// `MTLCompareFunction` and `MTLSamplerBorderColor` values; LOD clamps as
/// float bits.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct SamplerArgs {
    pub(crate) min: u64,
    pub(crate) mag: u64,
    pub(crate) mip: u64,
    pub(crate) u: u64,
    pub(crate) v: u64,
    pub(crate) w: u64,
    pub(crate) compare: u64,
    pub(crate) anisotropy: u64,
    pub(crate) lod_min: u64,
    pub(crate) lod_max: u64,
    pub(crate) border: u64,
    pub(crate) normalized: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) resource_id: u64,
}

#[cfg(all(test, victory_dxc_metal))]
#[repr(C)]
#[derive(Default)]
pub(crate) struct RegionArgs {
    pub(crate) texture: u64,
    /// 1 uploads from `memory`, 0 reads into it.
    pub(crate) write: u64,
    pub(crate) level: u64,
    pub(crate) slice: u64,
    pub(crate) x: u64,
    pub(crate) y: u64,
    pub(crate) z: u64,
    pub(crate) width: u64,
    pub(crate) height: u64,
    pub(crate) depth: u64,
    pub(crate) memory: u64,
    pub(crate) row_bytes: u64,
    pub(crate) image_bytes: u64,
    pub(crate) ok: u64,
}

/// A NUL-ended byte array as text.
pub(crate) fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

type UnixCall = unsafe extern "system" fn(u64, u32, *mut c_void) -> i32;
type QueryMemory = unsafe extern "system" fn(*mut c_void, *const c_void, i32, *mut c_void, usize, *mut usize) -> i32;

/// The loaded library.
pub(crate) struct Bridge {
    handle: u64,
    unix_call: UnixCall,
}

/// `NtQueryVirtualMemory`'s class for a module's unix library (Wine's
/// `MemoryWineUnixFuncs`).
const WINE_UNIX_FUNCS: i32 = 1000;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

impl Bridge {
    /// Loads the stub and finds its unix library.
    pub(crate) fn load() -> Result<Bridge, String> {
        let path = std::env::var("VICTORY_METAL_DLL").unwrap_or_else(|_| "victory_metal.dll".into());
        // SAFETY: plain loader calls with NUL-ended names; the function
        // pointers have the types of Wine's exports.
        unsafe {
            let module = LoadLibraryW(wide(&path).as_ptr());
            if module.is_null() {
                return Err(format!(
                    "{path} did not load (set VICTORY_METAL_DLL to the stub's path, and put its folder's parent on WINEDLLPATH)"
                ));
            }
            let ntdll = GetModuleHandleW(wide("ntdll.dll").as_ptr());
            let query = GetProcAddress(ntdll, c"NtQueryVirtualMemory".as_ptr().cast());
            let call = GetProcAddress(ntdll, c"__wine_unix_call".as_ptr().cast());
            let (Some(query), Some(call)) = (query, call) else {
                return Err("ntdll has no __wine_unix_call (not under Wine?)".into());
            };
            let query: QueryMemory = std::mem::transmute(query);
            let mut handle = 0u64;
            // The current process: the pseudo-handle -1.
            let status = query(
                -1isize as *mut c_void,
                module.cast_const(),
                WINE_UNIX_FUNCS,
                (&raw mut handle).cast(),
                size_of::<u64>(),
                std::ptr::null_mut(),
            );
            if status != 0 || handle == 0 {
                return Err(format!(
                    "{path} loaded without its unix library (status {status:#x}): is it the stamped stub, and is \
                     victory_metal.so in x86_64-unix beside its folder on WINEDLLPATH?"
                ));
            }
            Ok(Bridge { handle, unix_call: std::mem::transmute(call) })
        }
    }

    /// Runs entry `call` with `args`; its status (0 when the call ran; the
    /// struct says how it went).
    ///
    /// # Safety
    /// `T` is the struct entry `call` reads and writes, and every address
    /// in it is valid for what the entry does with it.
    pub(crate) unsafe fn call<T>(&self, call: Call, args: &mut T) -> i32 {
        // SAFETY: the caller passes the entry's struct.
        unsafe { (self.unix_call)(self.handle, call as u32, (args as *mut T).cast()) }
    }

    pub(crate) fn small_pass_ready(&self) -> bool {
        let mut there = 0u64;
        // SAFETY: one initialized word, written before return.
        let status = unsafe { self.call(Call::SmallPassReady, &mut there) };
        status == 0 && there == 1
    }

    pub(crate) fn wires_ready(&self) -> bool {
        let mut there = 1u64;
        // SAFETY: one initialized word, read and written before return.
        let status = unsafe { self.call(Call::RainReady, &mut there) };
        status == 0 && there == 1
    }

    /// mac: the library's ABI, asked without making the device ([`Call::Init`]
    /// with ABI 0 answers with its own and does nothing else).
    pub(crate) fn library_abi(&self) -> u64 {
        let mut init = InitArgs {
            abi: 0,
            ok: 0,
            completion: 0,
            errors: 0,
            gpu_ns: 0,
            mod_menu: 0,
            max_buffer: 0,
            working_set: 0,
            unified: 0,
            max_samplers: 0,
            name: [0; 64],
            err: [0; 128],
        };
        // SAFETY: the entry's struct; with a wrong ABI it only writes it.
        unsafe { self.call(Call::Init, &mut init) };
        init.abi
    }

    /// The calling thread's processor time so far in nanoseconds, as macOS
    /// counts it. (Under Wine `GetThreadTimes` gives the whole process's for
    /// the calling thread, and 0 for another.)
    pub(crate) fn thread_cpu_ns(&self) -> u64 {
        self.thread_cpu()[0]
    }

    /// That, and the calling thread's priority as macOS has it: the base one
    /// and the one it is scheduled at now, each plus 1 (0: not known).
    pub(crate) fn thread_cpu(&self) -> [u64; 3] {
        let mut words = [0u64; 3];
        // SAFETY: the entry's struct, three words it writes.
        unsafe { self.call(Call::ThreadCpu, &mut words) };
        words
    }

    /// The calling thread's importance on macOS, each word plus 1000
    /// (`thread_rank` in the library): `[want, 0, 0]` raises it to `want` if
    /// it stands lower, and gives `[want, had, set]` (`had` 0: left alone);
    /// `[0, had, set]` gives it `had` back, unless it was set meanwhile.
    pub(crate) fn thread_rank(&self, mut words: [u64; 3]) -> [u64; 3] {
        // SAFETY: the entry's struct, three words it reads and writes.
        unsafe { self.call(Call::ThreadRank, &mut words) };
        words
    }

    /// [`ThreadLevel`] of `port` with `how`.
    pub(crate) fn thread_level(&self, port: u64, how: u64) -> ThreadLevel {
        let mut a = ThreadLevel { port, how, ..ThreadLevel::default() };
        // SAFETY: the entry's struct, which it fills.
        unsafe { self.call(Call::ThreadLevel, &mut a) };
        a
    }

    /// mac (`VICTORY_EXIT_BY_HOST=1`): ends the process in the library with
    /// `code` as its exit code ([`Call::ProcessExit`]). Does not come back.
    pub(crate) fn process_exit(&self, code: u32) {
        let mut code = code;
        // SAFETY: the entry reads one 32-bit word.
        unsafe { (self.unix_call)(self.handle, Call::ProcessExit as u32, (&raw mut code).cast()) };
    }

    /// Runs [`Call::Nop`]: the cost of a call.
    pub(crate) fn nop(&self) {
        // SAFETY: the entry reads nothing.
        unsafe { (self.unix_call)(self.handle, Call::Nop as u32, std::ptr::null_mut()) };
    }
}
