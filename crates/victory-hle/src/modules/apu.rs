//! The console's audio decoder (`xapu.dll`): Opus packets in, float PCM out.
//!
//! A title connects once for one kind of processing, gets a block of memory
//! for its packets and output, and then queues per-stream commands
//! (activate, process, reset, deactivate) and dequeues one result per
//! command. We decode each command when it is queued, so its result is ready
//! at once; the order of results is the order of commands.
//!
//! mac: with `VICTORY_APU_THREADS` threads of their own decode ([`workers`]); the order of the results stays.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

// mac (`VICTORY_SOUND_SSE`): the crate's decoder without the switch.
use super::sound_sse::Opus;
use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

mod workers;

const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// Processing kinds; only plain decoding is implemented.
const DECODE_OPUS: u32 = 1;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command option: signal the connection's event when the result is ready.
const SIGNAL: u32 = 1;
/// Connect options.
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz (120 ms).
const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

// SAFETY: the raw pointers are title addresses carried through, never
// dereferenced after the result is made.
unsafe impl Send for ApuResult {}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    event: HANDLE,
    options: u32,
    per_stream: u32,
    // On the synchronous path the enqueue lock serializes decoding through
    // publication. Result readers only take the short completion lock.
    decoder: Mutex<DecodeState>,
    state: Mutex<State>,
    /// mac (`VICTORY_APU_THREADS`): the threads that decode; none without the switch.
    workers: Option<workers::Pool>,
}

struct DecodeState {
    streams: Vec<Option<Opus>>,
    pcm: Vec<f32>,
}

struct State {
    /// Results not yet dequeued, per stream.
    queued: Vec<u32>,
    results: VecDeque<ApuResult>,
    commands: u32,
    dequeued: u32,
}

fn lock(c: &Connection) -> std::sync::MutexGuard<'_, State> {
    c.state.lock().unwrap_or_else(|e| e.into_inner())
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    connect(input, output, handle, workers::asked())
}

/// [`XApuConnect`], with `threads` threads to decode (0: the commands are decoded as they are queued).
fn connect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
    threads: usize,
) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    if input.process != DECODE_OPUS {
        // shortcut: rate conversion (decode-convert, PCM convert) is not
        // implemented; add a resampler if a title connects for it.
        tracing::warn!(
            process = input.process,
            "audio decoder: processing kind not implemented"
        );
        return E_NOTIMPL;
    }
    if input.frames_per_output != 0 {
        return E_INVALIDARG;
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    // SAFETY: non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        // SAFETY: plain auto-reset event, no name.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            // SAFETY: allocated above with `layout`.
            unsafe { std::alloc::dealloc(memory, layout) };
            return E_OUTOFMEMORY;
        }
        event
    } else {
        std::ptr::null_mut()
    };
    let streams = input.streams as usize;
    tracing::info!(
        streams,
        memory = input.memory,
        options = input.options,
        "audio decoder connected"
    );
    let workers = workers::Pool::new(
        threads,
        streams,
        event,
        input.options,
        input.commands_per_stream,
        (memory as usize, memory as usize + input.memory as usize),
    );
    // Only synchronous decoders use these vectors. Preserve the single-thread
    // fallback when the requested worker pool could not be created.
    let direct = if workers.is_some() { 0 } else { streams };
    let connection = Box::new(Connection {
        memory,
        layout,
        event,
        options: input.options,
        per_stream: input.commands_per_stream,
        decoder: Mutex::new(DecodeState {
            streams: (0..direct).map(|_| None).collect(),
            pcm: Vec::new(),
        }),
        state: Mutex::new(State {
            queued: vec![0; direct],
            results: VecDeque::with_capacity(direct * input.commands_per_stream as usize),
            commands: 0,
            dequeued: 0,
        }),
        workers,
    });
    // SAFETY: checked non-null.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(Box::into_raw(connection));
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XApuConnect`; disconnected once.
    let mut connection = unsafe { Box::from_raw(handle) };
    // mac (`VICTORY_APU_THREADS`): nothing is given back while a thread still decodes into the connection's memory. Where
    // the threads did not come to an end (said there), the memory and the event stay: lost once, and written to by nobody
    // else.
    if let Some(pool) = connection.workers.take()
        && !pool.close()
    {
        std::mem::forget(connection);
        return S_OK;
    }
    if !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { CloseHandle(connection.event) };
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

pub extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    // mac (`VICTORY_APU_THREADS`; nothing but this look without it): the command is handed on to a thread, copied
    // whole, for the title's structure lives only until this returns.
    if let Some(pool) = &connection.workers {
        // A rejected stream only has to supply the common command header.
        if !pool.has_stream(id.stream as usize) {
            return INVALID_STREAM;
        }
        let work = match id.kind {
            // SAFETY: an activate command is this struct.
            ACTIVATE => Some(workers::Work::Activate { channels: unsafe { command.cast::<Activate>().read_unaligned() }.channels }),
            DEACTIVATE => Some(workers::Work::Deactivate),
            RESET => Some(workers::Work::Reset),
            NOTIFY => Some(workers::Work::Notify),
            // SAFETY: a process command is this struct.
            PROCESS => Some(workers::Work::Process(unsafe { command.cast::<Process>().read_unaligned() })),
            _ => None,
        };
        return pool.enqueue(id, work, total);
    }
    let mut decode = connection.decoder.lock().unwrap_or_else(|e| e.into_inner());
    let stream = id.stream as usize;
    if stream >= decode.streams.len() {
        return INVALID_STREAM;
    }
    // While decode is held only dequeue can change this count, and it can
    // only make more room. Never hold the result lock through an Opus job.
    if lock(connection).queued[stream] >= connection.per_stream {
        return QUEUE_FULL;
    }
    let mut result = ApuResult {
        id,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: std::ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: std::ptr::null(),
    };
    let DecodeState { streams, pcm } = &mut *decode;
    let decoder = &mut streams[stream];
    match id.kind {
        ACTIVATE => {
            // SAFETY: an activate command is this struct.
            let channels = unsafe { command.cast::<Activate>().read_unaligned() }.channels;
            tracing::debug!(stream, channels, "Opus stream activated");
            result.error = if decoder.is_some() {
                ALREADY_ACTIVE
            } else if !(1..=2).contains(&channels) {
                E_INVALIDARG
            } else {
                match Opus::new(channels as usize) {
                    Some(d) => {
                        *decoder = Some(d);
                        S_OK
                    }
                    None => E_INVALIDARG,
                }
            };
        }
        DEACTIVATE => *decoder = None,
        RESET => {
            if let Some(d) = decoder {
                d.reset();
            }
        }
        NOTIFY => {}
        PROCESS => {
            // SAFETY: a process command is this struct.
            let command = unsafe { command.cast::<Process>().read_unaligned() };
            match decoder {
                Some(d) => process(d, pcm, connection.options, &command, &mut result),
                None => result.error = INVALID_STREAM,
            }
        }
        _ => return INVALID_COMMAND,
    }
    let mut state = lock(connection);
    state.queued[stream] += 1;
    state.commands = state.commands.wrapping_add(1);
    state.results.push_back(result);
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.commands) };
    }
    if id.options & SIGNAL != 0 && !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { SetEvent(connection.event) };
    }
    S_OK
}

/// Decodes one packet into the command's output buffer, keeping the frames
/// from `first_frame` on, at most `frame_count` of them.
fn process(
    decoder: &mut Opus,
    pcm: &mut Vec<f32>,
    options: u32,
    command: &Process,
    result: &mut ApuResult,
) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    if input.is_null() || output.is_null() || input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    // SAFETY: the title's packet in its connection memory.
    let packet = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
    let samples = MAX_FRAMES * channels;
    if pcm.len() < samples {
        pcm.resize(samples, 0.0);
    }
    let decoded = match decoder.decode(packet, MAX_FRAMES, &mut pcm[..samples]) {
        Some(n) => n,
        None => {
            result.error = BAD_PACKET;
            return;
        }
    };
    // Only the prefix that this packet decoded belongs to this result.
    let first = (command.first_frame as usize).min(decoded);
    let frames = (decoded - first)
        .min(command.frame_count as usize)
        .min(output_length as usize / (4 * channels));
    let kept = &pcm[first * channels..(first + frames) * channels];
    // mac (`VICTORY_AUDIO_COUNT`, log only): how loud it is.
    let bytes = frames * channels * 4;
    if bytes > 0 {
        // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
        // writing raw bytes avoids requiring 4-byte alignment on the title's `*mut u8`.
        let out = unsafe { std::slice::from_raw_parts_mut(output, bytes) };
        if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
        } else {
            for (dst, &sample) in out.as_chunks_mut::<4>().0.iter_mut().zip(kept) {
                *dst = sample.to_le_bytes();
            }
        }
    }
    result.frames = frames as u32;
    result.output_length = bytes as u32;
}

pub extern "system" fn XApuDequeueResult(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`.
    let connection = unsafe { &*handle };
    // mac (`VICTORY_APU_THREADS`).
    if let Some(pool) = &connection.workers {
        return pool.dequeue(out);
    }
    let mut state = lock(connection);
    let Some(result) = state.results.pop_front() else {
        return PENDING_RESULTS;
    };
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    // SAFETY: the title passes room for one result.
    unsafe { out.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: a connection from `XApuConnect`.
    let connection = unsafe { &*handle };
    // mac (`VICTORY_APU_THREADS`).
    if let Some(pool) = &connection.workers {
        let count = pool.result_count(total);
        super::audio_pacing::mixer_polled();
        return count;
    }
    let state = lock(connection);
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.dequeued) };
    }
    let count = state.results.len() as u32;
    drop(state);
    super::audio_pacing::mixer_polled();
    count
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusDecoder, OpusEncoder};

    fn id(kind: u32, stream: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 7,
            options: 0,
            context: 0x1234,
        }
    }

    #[test]
    fn result_poll_arms_two_short_waits_only_when_enabled() {
        use super::super::audio_pacing::consume_test_poll;
        let enabled = std::env::var("VICTORY_AUDIO_PACING").as_deref() == Ok("1");
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 2,
            commands_per_stream: 1,
            memory: 4096,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        // Drain any previous marker on a reused test thread.
        let _ = (consume_test_poll(), consume_test_poll());
        assert_eq!(XApuGetResultCount(std::ptr::null_mut(), std::ptr::null_mut()), 0);
        assert!(!consume_test_poll());
        let mut total = 99;
        assert_eq!(XApuGetResultCount(handle, &mut total), 0);
        assert_eq!(total, 0);
        std::thread::spawn(|| assert!(!consume_test_poll())).join().unwrap();
        assert_eq!(consume_test_poll(), enabled);
        assert_eq!(consume_test_poll(), enabled);
        assert!(!consume_test_poll());
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn completed_results_can_be_read_during_a_later_decode() {
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 2,
            commands_per_stream: 1,
            memory: 4096,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(connect(&input, &mut output, &mut handle, 0), S_OK);
        let ready = id(NOTIFY, 0);
        let submit = || XApuEnqueueCommand(handle, &ready, std::ptr::null_mut());
        assert_eq!(submit(), S_OK);
        assert_eq!(submit(), QUEUE_FULL);
        // SAFETY: local live connection. No worker survives the scope.
        let connection = unsafe { &*handle };
        let held = connection.decoder.lock().unwrap();
        let addr = handle as usize;
        let response = std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            scope.spawn(move || {
                let handle = addr as *mut Connection;
                let mut total = 99;
                let count = XApuGetResultCount(handle, &mut total);
                let mut out = std::mem::MaybeUninit::<ApuResult>::uninit();
                let status = XApuDequeueResult(handle, out.as_mut_ptr());
                let _ = tx.send((count, total, status));
            });
            let response = rx.recv_timeout(std::time::Duration::from_secs(2));
            drop(held);
            response
        });
        assert_eq!(response.unwrap(), (1, 0, S_OK));
        let mut total = 0;
        assert_eq!(XApuGetResultCount(handle, &mut total), 0);
        assert_eq!(total, 1);
        assert_eq!(submit(), S_OK);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_opus_as_the_title_drives_it() {
        assert_eq!(size_of::<ApuResult>(), 0x50);
        // 256 mono/stereo streams, two commands each, as the title connects.
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 256,
            commands_per_stream: 2,
            memory: 0x10_4000,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(connect(&input, &mut output, &mut handle, 0), S_OK);
        let base = output.memory.cast::<u8>();

        let activate = Activate {
            id: id(ACTIVATE, 3),
            channels: 2,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
            S_OK
        );

        // A 20 ms stereo packet of a 440 Hz tone.
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let process = Process {
            id: id(PROCESS, 3),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 0xf00 * 2,
            output: base.wrapping_add(0x14000),
        };
        let mut total = 0;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            S_OK
        );
        assert_eq!(total, 2);
        // Two results queued for stream 3: its queue is full.
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            QUEUE_FULL
        );
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 2);

        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let first = unsafe { result.assume_init() };
        let (kind, error, context) = (first.id.kind, first.error, first.id.context);
        assert_eq!((kind, error, context), (ACTIVATE, S_OK, 0x1234));
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let decoded = unsafe { result.assume_init() };
        let (kind, error, frames, length) = (
            decoded.id.kind,
            decoded.error,
            decoded.frames,
            decoded.output_length,
        );
        assert_eq!((kind, error, frames, length), (PROCESS, S_OK, 960, 960 * 8));
        // SAFETY: the decoder wrote 960 stereo frames there.
        let pcm =
            unsafe { std::slice::from_raw_parts(base.wrapping_add(0x14000).cast::<f32>(), 1920) };
        let energy: f32 = pcm.iter().map(|s| s * s).sum::<f32>() / 1920.0;
        assert!(energy > 0.01, "decoded a tone, energy {energy}");
        assert_eq!(
            XApuDequeueResult(handle, result.as_mut_ptr()),
            PENDING_RESULTS
        );
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);

        // A process on a stream that was never activated fails in its result.
        let mut stray = process;
        stray.id.stream = 4;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const stray).cast(), &mut total),
            S_OK
        );
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let error = unsafe { result.assume_init() }.error;
        assert_eq!(error, INVALID_STREAM);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    #[ignore = "times production XApu commands with a synthetic Opus packet"]
    fn benchmark_opus_commands() {
        const ROUNDS: usize = 512;
        const WARMUP: usize = 64;
        const FRAMES: usize = 960;
        let tone: Vec<f32> = (0..FRAMES * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0; 1500];
        let n = encoder.encode(&tone, FRAMES, &mut packet).unwrap();
        let mut reference = OpusDecoder::new(48_000, 2).unwrap();
        let mut expected = vec![0.; MAX_FRAMES * 2];
        for _ in 0..WARMUP + ROUNDS {
            assert_eq!(
                reference
                    .decode(&packet[..n], MAX_FRAMES, &mut expected)
                    .unwrap(),
                FRAMES
            );
        }
        let expected: Vec<_> = expected[..FRAMES * 2]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();

        for sample in 0..=7 {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 1,
                commands_per_stream: 1,
                memory: 64 << 10,
                frames_per_output: 0,
                options: 0,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(connect(&input, &mut output, &mut handle, 0), S_OK);
            let base = output.memory.cast::<u8>();
            // SAFETY: packet fits before the output range in connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            let call = |command| {
                let mut result = std::mem::MaybeUninit::<ApuResult>::uninit();
                assert_eq!(
                    XApuEnqueueCommand(handle, command, std::ptr::null_mut()),
                    S_OK
                );
                assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
                // SAFETY: S_OK from dequeue initialized the result.
                unsafe { result.assume_init() }
            };
            let activate = Activate {
                id: id(ACTIVATE, 0),
                channels: 2,
                init_length: 0,
                init: std::ptr::null(),
                start_pitch: 1.0,
                processing_length: 0,
                processing: std::ptr::null_mut(),
            };
            assert_eq!({ call((&raw const activate).cast()).error }, S_OK);
            let address = base.wrapping_add(2048);
            let request = Process {
                id: id(PROCESS, 0),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: FRAMES as u32,
                input_length: n as u32,
                input: base,
                output_length: (FRAMES * 8) as u32,
                output: address,
            };
            let run = |rounds| {
                for _ in 0..rounds {
                    let done = call((&raw const request).cast());
                    assert_eq!((done.error, done.frames), (S_OK, FRAMES as u32));
                }
            };
            run(WARMUP);
            let start = std::time::Instant::now();
            run(ROUNDS);
            let elapsed = start.elapsed();
            // SAFETY: the last command wrote this range in connection memory.
            let pcm = unsafe { std::slice::from_raw_parts(address, FRAMES * 8) };
            assert_eq!(pcm, expected);
            assert_eq!(XApuDisconnect(handle), S_OK);
            if sample != 0 {
                eprintln!(
                    "opus-command sample={sample} decodes={ROUNDS} wall_ns={}",
                    elapsed.as_nanos()
                );
            }
        }
    }

    #[test]
    fn decodes_into_unaligned_output_interleaved_and_deinterleaved() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| {
                let phase = (i / 2) as f32 * std::f32::consts::TAU / 48_000.0;
                if i % 2 == 0 {
                    (phase * 440.0).sin() * 0.5
                } else {
                    (phase * 880.0).sin() * 0.25
                }
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        for (options, deinterleaved) in [(0u32, false), (DEINTERLEAVED_OUTPUT, true)] {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 4,
                commands_per_stream: 4,
                memory: 0x4_0000,
                frames_per_output: 0,
                options,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(connect(&input, &mut output, &mut handle, 0), S_OK);
            let base = output.memory.cast::<u8>();

            // Invalid channel counts fail cleanly without activating the stream.
            for bad_channels in [0u32, 3, u32::MAX] {
                let bad = Activate {
                    id: id(ACTIVATE, 0),
                    channels: bad_channels,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const bad).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, E_INVALIDARG, "channels={bad_channels}");
            }

            // Activate two identical stereo decoders so aligned and unaligned outputs match bit-for-bit.
            for stream in [0u32, 1] {
                let activate = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, S_OK);
            }

            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            let aligned_out = base.wrapping_add(0x10000);
            let unaligned_out = base.wrapping_add(0x20001); // 1 mod 4: misaligned for f32

            for (stream, out_ptr, frame_count) in [
                (0u32, aligned_out, 960u32),
                (1u32, unaligned_out, 960u32),
                (1u32, base.wrapping_add(0x30003), 0u32), // zero frames at misaligned ptr
            ] {
                let proc_cmd = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count,
                    input_length: n as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: out_ptr,
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const proc_cmd).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let decoded = unsafe { res.assume_init() };
                let (err, frames, len) = (decoded.error, decoded.frames, decoded.output_length);
                assert_eq!((err, frames, len), (S_OK, frame_count, frame_count * 8));
            }

            // SAFETY: both output regions are inside connection memory and hold 960 * 8 bytes.
            let (aligned_bytes, unaligned_bytes) = unsafe {
                (
                    std::slice::from_raw_parts(aligned_out, 960 * 8),
                    std::slice::from_raw_parts(unaligned_out, 960 * 8),
                )
            };
            assert_eq!(
                unaligned_bytes, aligned_bytes,
                "unaligned output must match aligned output (deinterleaved={deinterleaved})"
            );
            let samples: Vec<f32> = unaligned_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            let energy: f32 = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            assert!(
                energy > 0.01,
                "expected decoded tone (deinterleaved={deinterleaved}), energy={energy}"
            );
            // Switch from the warmed stereo scratch to a mono decoder and crop
            // to an unaligned output. Compare against a fresh decoder and check
            // that neither stale stereo samples nor a partial f32 escape.
            let mono = Activate {
                id: id(ACTIVATE, 2),
                channels: 1,
                init_length: 0,
                init: std::ptr::null(),
                start_pitch: 1.0,
                processing_length: 0,
                processing: std::ptr::null_mut(),
            };
            let submit = |command| {
                assert_eq!(
                    XApuEnqueueCommand(handle, command, std::ptr::null_mut()),
                    S_OK
                );
                let mut result = std::mem::MaybeUninit::<ApuResult>::uninit();
                assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
                // SAFETY: successful dequeue initialized the result.
                unsafe { result.assume_init() }
            };
            assert_eq!({ submit((&raw const mono).cast()).error }, S_OK);

            let mut expected = vec![0.0; MAX_FRAMES];
            let mut reference = OpusDecoder::new(48_000, 1).unwrap();
            let frames = reference
                .decode(&packet[..n], MAX_FRAMES, &mut expected)
                .unwrap();
            assert_eq!(frames, 960);
            let crop = base.wrapping_add(0x30003);
            // SAFETY: the crop output and its guard fit in the connection.
            unsafe { crop.write_bytes(0xa5, 18) };
            let command = Process {
                id: id(PROCESS, 2),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 917,
                frame_count: 8,
                input_length: n as u32,
                input: base,
                output_length: 17,
                output: crop,
            };
            let invalid = base.wrapping_add(0x1000);
            // SAFETY: this byte is in unused connection memory. Its packet
            // mode requires a frame count byte that the packet omits.
            unsafe { invalid.write(0xff) };
            let bad = Process {
                input: invalid,
                input_length: 1,
                ..command
            };
            let failed = submit((&raw const bad).cast());
            assert_eq!(
                (failed.error, failed.frames, failed.output_length),
                (BAD_PACKET, 0, 0)
            );
            // SAFETY: the guarded output is still inside the connection.
            assert_eq!(unsafe { std::slice::from_raw_parts(crop, 18) }, [0xa5; 18]);

            let got = submit((&raw const command).cast());
            assert_eq!((got.error, got.frames, got.output_length), (S_OK, 4, 16));
            // SAFETY: all 18 bytes remain inside connection memory.
            let crop = unsafe { std::slice::from_raw_parts(crop, 18) };
            let wanted: Vec<_> = expected[917..921]
                .iter()
                .flat_map(|sample| sample.to_le_bytes())
                .collect();
            assert_eq!(&crop[..16], wanted);
            assert_eq!(&crop[16..], [0xa5, 0xa5]);
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    // mac (`VICTORY_APU_THREADS`): the same commands through the title's own thread and through threads of their own.

    /// A result with its two pointers as places in the connection's memory (`u64::MAX`: none).
    type Told = [u64; 15];

    fn told(result: &ApuResult, base: *mut u8) -> Told {
        let r = *result;
        let place = |at: usize| if at == 0 { u64::MAX } else { (at - base as usize) as u64 };
        let id = r.id;
        [
            u64::from(id.kind),
            u64::from(id.stream),
            u64::from(id.sequence),
            u64::from(id.options),
            id.context,
            u64::from(r.state),
            r.state_data,
            r.usec,
            r.error as u32 as u64,
            u64::from(r.frames),
            u64::from(r.output_length),
            place(r.output as usize),
            u64::from(r.pitch.to_bits()),
            u64::from(r.input_length),
            place(r.input as usize),
        ]
    }

    const SCRIPT_STREAMS: u32 = 6;
    const PACKET_ROOM: usize = 0x200;
    const OUTPUT_AT: usize = 0x1_0000;
    const OUTPUT_ROOM: usize = 0x2000;
    const OUTPUTS: usize = 0x30;

    /// Three packets of 20 ms for each of the script's streams: a tone, the same tone going silent, and silence, so
    /// that the decoder's memory runs down into very small numbers. Stream `s` has 1 + s % 2 channels.
    fn script_packets() -> Vec<Vec<Vec<u8>>> {
        (0..SCRIPT_STREAMS as usize)
            .map(|s| {
                let channels = 1 + s % 2;
                let mut encoder = OpusEncoder::new(48_000, channels, Application::Audio).unwrap();
                (0..3)
                    .map(|n| {
                        let pcm: Vec<f32> = (0..960 * channels)
                            .map(|i| {
                                let t = (i / channels) as f32;
                                let loud = match n {
                                    0 => 0.5,
                                    1 => 0.5 * (1.0 - t / 960.0),
                                    _ => 0.0,
                                };
                                (t * (220.0 + 110.0 * s as f32) * std::f32::consts::TAU / 48_000.0).sin() * loud
                            })
                            .collect();
                        let mut packet = [0u8; PACKET_ROOM];
                        let length = encoder.encode(&pcm, 960, &mut packet).unwrap();
                        packet[..length].to_vec()
                    })
                    .collect()
            })
            .collect()
    }

    /// The script: commands for six streams as the title queues them, with what is refused at once and what fails in
    /// its result, through a connection with `threads` threads (0: decoded as queued). Every answer of the queueing,
    /// every result in the order it was given out, and all the bytes the decoder wrote.
    fn script(threads: usize, options: u32, packets: &[Vec<Vec<u8>>]) -> (Vec<HRESULT>, Vec<Told>, Vec<u8>) {
        let input = ConnectInput { process: DECODE_OPUS, streams: 16, commands_per_stream: 4, memory: 0x8_0000, frames_per_output: 0, options };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(connect(&input, &mut output, &mut handle, threads), S_OK);
        let base = output.memory.cast::<u8>();
        // SAFETY: a connection just made.
        assert_eq!(unsafe { &*handle }.workers.is_some(), threads != 0);
        for (s, of_stream) in packets.iter().enumerate() {
            for (n, packet) in of_stream.iter().enumerate() {
                // SAFETY: inside the connection's memory, below the outputs.
                unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base.add((3 * s + n) * PACKET_ROOM), packet.len()) };
            }
        }
        // (A packet that is none: one byte whose kind asks for a count the packet does not have.)
        let bad_at = 3 * packets.len() * PACKET_ROOM;
        // SAFETY: inside the connection's memory.
        unsafe { base.add(bad_at).write(0xff) };

        let (mut answers, mut results, mut outputs) = (Vec::new(), Vec::new(), 0usize);
        let mut owed = 0usize;
        let queue = |command: *const CommandId, answers: &mut Vec<HRESULT>, owed: &mut usize| {
            let mut total = 0;
            let answer = XApuEnqueueCommand(handle, command, &mut total);
            answers.push(answer);
            answers.push(total as HRESULT);
            if answer == S_OK {
                *owed += 1;
            }
        };
        let plain = |kind: u32, stream: u32, sequence: u32| CommandId { kind, stream, sequence, options: 0, context: 0x1000 + u64::from(sequence) };
        let activate = |stream: u32, channels: u32, sequence: u32| Activate {
            id: plain(ACTIVATE, stream, sequence),
            channels,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        let mut decode = |stream: u32, packet_at: usize, length: usize, first_frame: u32, frame_count: u32, sequence: u32| {
            assert!(outputs < OUTPUTS);
            let command = Process {
                id: plain(PROCESS, stream, sequence),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame,
                frame_count,
                input_length: length as u32,
                input: base.wrapping_add(packet_at),
                output_length: OUTPUT_ROOM as u32,
                // (Not on a multiple of four: the title's pointer may be any.)
                output: base.wrapping_add(OUTPUT_AT + outputs * OUTPUT_ROOM + 1),
            };
            outputs += 1;
            command
        };
        // Every result owed, in the order it is given out; with threads the title is told "none yet" meanwhile.
        let drain = |owed: &mut usize, results: &mut Vec<Told>| {
            let began = std::time::Instant::now();
            while *owed > 0 {
                let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
                match XApuDequeueResult(handle, result.as_mut_ptr()) {
                    S_OK => {
                        // SAFETY: written above.
                        results.push(told(&unsafe { result.assume_init() }, base));
                        *owed -= 1;
                    }
                    PENDING_RESULTS => {
                        assert!(threads != 0, "a result was not there at once without threads");
                        assert!(began.elapsed() < std::time::Duration::from_secs(20), "the results never came");
                        std::thread::yield_now();
                    }
                    other => panic!("dequeue answered {other:#x}"),
                }
            }
            let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
            assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), PENDING_RESULTS);
            assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 0);
        };

        let streams = packets.len() as u32;
        let mut sequence = 0;
        let mut next = || {
            sequence += 1;
            sequence
        };
        // Each stream is activated and decodes two packets; the streams' commands lie between one another.
        for s in 0..streams {
            let command = activate(s, 1 + s % 2, next());
            queue((&raw const command).cast(), &mut answers, &mut owed);
        }
        for n in 0..2 {
            for s in 0..streams {
                let length = packets[s as usize][n].len();
                let command = decode(s, (3 * s as usize + n) * PACKET_ROOM, length, 0, 960, next());
                queue((&raw const command).cast(), &mut answers, &mut owed);
            }
        }
        // What fails in its result: a stream activated twice, one with three channels, a packet for a stream that is not
        // active. And what is refused at once: a stream that is none, a fifth command for a stream, a kind that is none.
        let twice = activate(0, 1, next());
        queue((&raw const twice).cast(), &mut answers, &mut owed);
        let three = activate(7, 3, next());
        queue((&raw const three).cast(), &mut answers, &mut owed);
        let stray = decode(8, 0, packets[0][0].len(), 0, 960, next());
        queue((&raw const stray).cast(), &mut answers, &mut owed);
        let nowhere = plain(RESET, 16, next());
        queue(&raw const nowhere, &mut answers, &mut owed);
        let fifth = plain(RESET, 0, next());
        queue(&raw const fifth, &mut answers, &mut owed);
        let unknown = plain(99, 1, next());
        queue(&raw const unknown, &mut answers, &mut owed);
        drain(&mut owed, &mut results);

        // A reset, a part of the third packet, a packet that is none, and the stream is deactivated.
        for s in 0..streams {
            let reset = plain(RESET, s, next());
            queue(&raw const reset, &mut answers, &mut owed);
            let length = packets[s as usize][2].len();
            let part = decode(s, (3 * s as usize + 2) * PACKET_ROOM, length, 100, 500, next());
            queue((&raw const part).cast(), &mut answers, &mut owed);
            let bad = decode(s, bad_at, 1, 0, 960, next());
            queue((&raw const bad).cast(), &mut answers, &mut owed);
            let off = plain(DEACTIVATE, s, next());
            queue(&raw const off, &mut answers, &mut owed);
        }
        drain(&mut owed, &mut results);
        // A stream that was deactivated decodes nothing; a note is answered.
        for s in 0..streams {
            let late = decode(s, 3 * s as usize * PACKET_ROOM, packets[s as usize][0].len(), 0, 960, next());
            queue((&raw const late).cast(), &mut answers, &mut owed);
            let note = plain(NOTIFY, s, next());
            queue(&raw const note, &mut answers, &mut owed);
        }
        drain(&mut owed, &mut results);
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
        answers.push(dequeued as HRESULT);
        // SAFETY: the outputs' part of the connection's memory, which nothing writes now.
        let written = unsafe { std::slice::from_raw_parts(base.add(OUTPUT_AT), OUTPUTS * OUTPUT_ROOM) }.to_vec();
        assert_eq!(XApuDisconnect(handle), S_OK);
        (answers, results, written)
    }

    /// Runs `f` with this thread's floats flushing very small numbers to zero (`flush`) or not, as the title's mixer
    /// has them set, and puts the thread's control word back.
    #[cfg(any(target_arch = "x86_64", target_arch = "arm64ec"))]
    fn with_floats<T>(flush: bool, f: impl FnOnce() -> T) -> T {
        use workers::floats::{FLUSH, get, set};
        let was = get();
        set(if flush { was | FLUSH } else { was & !FLUSH });
        let got = f();
        set(was);
        got
    }

    /// The stand of sameness: with one, two and four threads the title gets the answers, the results in the order, and
    /// the decoded bytes it gets without them. With the floats flushing to zero and not, interleaved output and not.
    #[cfg(any(target_arch = "x86_64", target_arch = "arm64ec"))]
    #[test]
    fn threads_give_the_title_what_its_own_thread_gave() {
        let packets = script_packets();
        for flush in [false, true] {
            for options in [1, 1 | DEINTERLEAVED_OUTPUT] {
                let (answers, results, written) = with_floats(flush, || script(0, options, &packets));
                // (What the script itself is to give: decoded sound, and each kind of failure once at least.)
                let errors: Vec<u32> = results.iter().map(|r| r[8] as u32).collect();
                for expected in [S_OK, ALREADY_ACTIVE, E_INVALIDARG, INVALID_STREAM, BAD_PACKET] {
                    assert!(errors.contains(&(expected as u32)), "no result with {expected:#x}");
                }
                assert!(answers.contains(&QUEUE_FULL) && answers.contains(&INVALID_COMMAND) && answers.contains(&INVALID_STREAM));
                assert!(written.iter().filter(|&&b| b != 0).count() > 10_000, "nothing was decoded");
                for threads in [1, 2, 4] {
                    let (their_answers, their_results, their_bytes) = with_floats(flush, || script(threads, options, &packets));
                    assert_eq!(their_answers, answers, "{threads} threads, flush {flush}, options {options}: the queueing's answers");
                    assert_eq!(their_results, results, "{threads} threads, flush {flush}, options {options}: the results or their order");
                    let differs = their_bytes.iter().zip(&written).position(|(a, b)| a != b);
                    assert_eq!(differs, None, "{threads} threads, flush {flush}, options {options}: the decoded bytes differ first at {differs:x?}");
                }
            }
        }
    }

    /// A thread that decodes has the float control word of the thread that queued the command, whichever it is.
    #[cfg(any(target_arch = "x86_64", target_arch = "arm64ec"))]
    #[test]
    fn a_decoding_thread_computes_as_the_thread_that_queued() {
        use workers::floats::{FLUSH, get};
        let input = ConnectInput { process: DECODE_OPUS, streams: 4, commands_per_stream: 4, memory: 0x1000, frames_per_output: 0, options: 1 };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(connect(&input, &mut output, &mut handle, 2), S_OK);
        // SAFETY: a connection just made, with threads.
        let pool = unsafe { &*handle }.workers.as_ref().expect("threads");
        for flush in [true, false, true] {
            let word = with_floats(flush, || {
                let id = CommandId { kind: NOTIFY, stream: 1, sequence: 1, options: 0, context: 0 };
                assert_eq!(pool.enqueue(id, Some(workers::Work::Floats), std::ptr::null_mut()), S_OK);
                get()
            });
            assert_eq!(word & FLUSH != 0, flush);
            let began = std::time::Instant::now();
            let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
            while XApuDequeueResult(handle, result.as_mut_ptr()) == PENDING_RESULTS {
                assert!(began.elapsed() < std::time::Duration::from_secs(20));
                std::thread::yield_now();
            }
            // SAFETY: written above.
            let state_data = unsafe { result.assume_init() }.state_data;
            assert_eq!(state_data, word, "flush {flush}");
        }
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    /// What the title's thread computes by outlives our reading the clock on it.
    #[cfg(any(target_arch = "x86_64", target_arch = "arm64ec"))]
    #[test]
    fn the_float_control_word_outlives_the_clock() {
        use workers::floats::{FLUSH, get, keep};
        for flush in [true, false] {
            let (before, after) = with_floats(flush, || {
                let before = get();
                {
                    let _floats = keep();
                    std::hint::black_box(std::time::Instant::now());
                }
                (before, get())
            });
            assert_eq!(before & FLUSH != 0, flush);
            assert_eq!(after, before, "flush {flush}");
        }
    }

    /// Two of the title's threads queue commands for one stream at once: the stream's thread runs them in the order
    /// their results stand in, as the one lock gave it without the switch (Nina's review: the result's place and the
    /// job were once put under two locks, one after the other).
    #[test]
    fn commands_two_threads_queue_for_one_stream_run_in_the_order_of_their_results() {
        const EACH: u32 = 20_000;
        let input = ConnectInput { process: DECODE_OPUS, streams: 4, commands_per_stream: 16, memory: 0x1000, frames_per_output: 0, options: 1 };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(connect(&input, &mut output, &mut handle, 2), S_OK);
        // SAFETY: a connection just made, with threads.
        let pool = unsafe { &*handle }.workers.as_ref().expect("threads");
        let queue = |context: u64| {
            let mut queued = 0;
            while queued < EACH {
                let id = CommandId { kind: NOTIFY, stream: 2, sequence: queued, options: 0, context };
                match pool.enqueue(id, Some(workers::Work::Count), std::ptr::null_mut()) {
                    S_OK => queued += 1,
                    QUEUE_FULL => std::thread::yield_now(),
                    other => panic!("the queueing answered {other:#x}"),
                }
            }
        };
        std::thread::scope(|scope| {
            scope.spawn(|| queue(1));
            scope.spawn(|| queue(2));
            let began = std::time::Instant::now();
            // (What a thread has run is counted by that thread, and one thread has all of a stream's.)
            let mut next = 0u64;
            while next < 2 * u64::from(EACH) {
                let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
                match pool.dequeue(result.as_mut_ptr()) {
                    S_OK => {
                        // SAFETY: written above.
                        let run = unsafe { result.assume_init() }.state_data;
                        assert_eq!(run, next, "a command was run before one whose result stands before its own");
                        next += 1;
                    }
                    PENDING_RESULTS => {
                        assert!(began.elapsed() < std::time::Duration::from_secs(60), "the results never came");
                        std::thread::yield_now();
                    }
                    other => panic!("dequeue answered {other:#x}"),
                }
            }
        });
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    /// The event is set when a result whose command asked for it can be taken, and disconnecting right behind the
    /// queueing waits for the work.
    #[test]
    fn the_event_says_a_result_can_be_taken_and_disconnecting_waits() {
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let packets = script_packets();
        let input = ConnectInput { process: DECODE_OPUS, streams: 8, commands_per_stream: 8, memory: 0x8_0000, frames_per_output: 0, options: 1 | RESULT_EVENT };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(connect(&input, &mut output, &mut handle, 2), S_OK);
        assert!(!output.result_event.is_null());
        let base = output.memory.cast::<u8>();
        let packet = &packets[1][0];
        // SAFETY: inside the connection's memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, packet.len()) };
        let id = |kind: u32, stream: u32, options: u32| CommandId { kind, stream, sequence: 1, options, context: 0 };
        let activate = |stream: u32| Activate {
            id: id(ACTIVATE, stream, 0),
            channels: 2,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        let decode = |stream: u32, options: u32, slot: usize| Process {
            id: id(PROCESS, stream, options),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: packet.len() as u32,
            input: base,
            output_length: OUTPUT_ROOM as u32,
            output: base.wrapping_add(OUTPUT_AT + slot * OUTPUT_ROOM),
        };
        for stream in 0..4 {
            let command = activate(stream);
            assert_eq!(XApuEnqueueCommand(handle, (&raw const command).cast(), std::ptr::null_mut()), S_OK);
        }
        // The last command asks for the signal: it comes when that result and the four before it can be taken.
        let command = decode(3, SIGNAL, 0);
        assert_eq!(XApuEnqueueCommand(handle, (&raw const command).cast(), std::ptr::null_mut()), S_OK);
        // SAFETY: the connection's event.
        assert_eq!(unsafe { WaitForSingleObject(output.result_event, 20_000) }, 0);
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 5);
        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        for _ in 0..5 {
            assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        }
        // SAFETY: written above.
        let last = unsafe { result.assume_init() };
        assert_eq!(({ last.id }.kind, last.error, last.frames), (PROCESS, S_OK, 960));
        // Work queued and not waited for: disconnecting gives the memory back only after it.
        for (slot, stream) in [0, 1, 2, 3, 0, 1, 2, 3].into_iter().enumerate() {
            let command = decode(stream, 0, slot);
            assert_eq!(XApuEnqueueCommand(handle, (&raw const command).cast(), std::ptr::null_mut()), S_OK);
        }
        assert_eq!(XApuDisconnect(handle), S_OK);
    }
}
