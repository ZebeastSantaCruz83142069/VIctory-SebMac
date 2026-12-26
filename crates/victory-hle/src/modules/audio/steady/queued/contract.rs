// SPDX-License-Identifier: GPL-3.0-or-later
//! Exercise the actual COM update boundary without playing or recording audio.
use super::*;

#[test]
fn the_mixer_owns_exactly_one_packet_and_preserves_channels_across_stalls() {
    let (tx, rx) = mpsc::sync_channel(LIMIT + 2);
    let (give, free) = mpsc::sync_channel(LIMIT);
    let channels = 2;
    let frames = FRAMES as usize;
    for _ in 0..LIMIT {
        give.send(vec![f32::NAN; channels * frames].into_boxed_slice())
            .unwrap();
    }
    let stream: ISpatialAudioObjectRenderStream = Stream {
        kinds: vec![AudioObjectType_FrontLeft, AudioObjectType_FrontRight],
        mix: Arc::new(Mutex::new(Mix {
            planes: vec![[0.; FRAMES as usize]; channels].into_boxed_slice(),
            levels: vec![Channel::default(); channels],
            active: 0,
            submitted: 0,
            packet: None,
            free,
        })),
        tx,
        worker: None,
    }
    .into();
    // SAFETY: only local COM objects. Buffers are used strictly inside their update.
    unsafe {
        let mut available = 99;
        let mut count = 0;
        assert!(stream.EndUpdatingAudioObjects().is_err());
        let left = stream
            .ActivateSpatialAudioObject(AudioObjectType_FrontLeft)
            .unwrap();
        assert!(
            stream
                .ActivateSpatialAudioObject(AudioObjectType_FrontLeft)
                .is_err()
        );
        assert!(
            stream
                .ActivateSpatialAudioObject(AudioObjectType_Dynamic)
                .is_err()
        );
        let right = stream
            .ActivateSpatialAudioObject(AudioObjectType_FrontRight)
            .unwrap();
        right.SetVolume(0.5).unwrap();
        assert!(right.SetVolume(f32::NAN).is_err());
        let (mut out, mut length) = (std::ptr::null_mut(), 0);
        assert!(left.GetBuffer(&mut out, &mut length).is_err());
        for packet in 0..LIMIT {
            stream
                .BeginUpdatingAudioObjects(&mut available, &mut count)
                .unwrap();
            assert_eq!((available, count), (0, FRAMES));
            assert!(
                stream
                    .BeginUpdatingAudioObjects(&mut available, &mut count)
                    .is_err()
            );
            assert!(stream.Reset().is_err());
            assert!(stream.Stop().is_err());
            for (n, channel) in [&left, &right].iter().enumerate() {
                channel.GetBuffer(&mut out, &mut length).unwrap();
                assert_eq!(length, FRAMES * 4);
                let plane = std::slice::from_raw_parts_mut(out.cast::<f32>(), frames);
                assert!(plane.iter().all(|&v| v == 0.));
                plane.fill(if n == 0 { 0.25 } else { -(packet as f32) / 8. });
            }
            if packet + 1 == LIMIT {
                assert!(left.SetEndOfStream(FRAMES + 1).is_err());
                left.SetEndOfStream(35).unwrap();
            }
            stream.EndUpdatingAudioObjects().unwrap();
        }
        assert!(
            stream
                .BeginUpdatingAudioObjects(&mut available, &mut count)
                .is_err()
        );
        for packet in 0..LIMIT {
            let Msg::Data(data) = rx.recv().unwrap() else {
                panic!()
            };
            for (i, pair) in data.chunks_exact(2).enumerate() {
                assert_eq!(
                    pair[0],
                    if packet + 1 == LIMIT && i >= 35 {
                        0.
                    } else {
                        0.25
                    }
                );
                assert_eq!(pair[1], -(packet as f32) / 16.);
            }
            give.try_send(data).unwrap();
        }
        stream
            .BeginUpdatingAudioObjects(&mut available, &mut count)
            .unwrap();
        assert!(left.GetBuffer(&mut out, &mut length).is_err());
        stream.EndUpdatingAudioObjects().unwrap();
        let Msg::Data(data) = rx.recv().unwrap() else {
            panic!()
        };
        assert!(data.iter().all(|&x| x == 0.));
        drop(left);

        // Releasing an object before End must not reset its gain or restore
        // the invalid samples after its final frame. The same speaker is
        // available again as soon as the packet has been committed.
        stream
            .BeginUpdatingAudioObjects(&mut available, &mut count)
            .unwrap();
        let last = stream
            .ActivateSpatialAudioObject(AudioObjectType_FrontLeft)
            .unwrap();
        last.GetBuffer(&mut out, &mut length).unwrap();
        std::slice::from_raw_parts_mut(out.cast::<f32>(), frames).fill(0.75);
        last.SetVolume(0.5).unwrap();
        last.SetEndOfStream(2).unwrap();
        drop(last);
        let reuse = stream.ActivateSpatialAudioObject(AudioObjectType_FrontLeft);
        stream.EndUpdatingAudioObjects().unwrap();
        let Msg::Data(data) = rx.recv().unwrap() else {
            panic!()
        };
        assert_eq!(&data[..4], &[0.375, 0., 0.375, 0.]);
        assert!(data[4..].iter().all(|&x| x == 0.));
        assert!(reuse.is_err());
        stream
            .ActivateSpatialAudioObject(AudioObjectType_FrontLeft)
            .unwrap();
    }
}

#[test]
#[ignore = "requires a real render endpoint with spatial 48 kHz float support, never starts playback"]
fn opens_the_host_format_and_recycles_stopped_packets() -> Result<()> {
    use windows::Win32::System::Threading::CreateEventW;
    // SAFETY: initialize and balance the apartment on this test thread.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    }
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: all client references have already been dropped.
            unsafe { CoUninitialize() }
        }
    }
    let _apt = Apartment;
    // SAFETY: the event and params live throughout each open and no pointer escapes.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: ISpatialAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let formats = client.GetSupportedAudioObjectFormatEnumerator()?;
        let raw = formats.GetFormat(0)?;
        let fmt = raw.read_unaligned();
        assert!(supports(raw));
        println!(
            "host mask {:?} native maximum {:?} dynamic {:?}",
            client.GetNativeStaticObjectTypeMask(),
            client.GetMaxFrameCount(raw),
            client.GetMaxDynamicObjectCount()
        );
        // Wine may not expose a native spatial mask. Negotiate both ordinary
        // stereo and the interleaved 7.1 mix explicitly with shared WASAPI.
        for n in [2, 8] {
            let mask = AudioObjectType(
                SPEAKERS
                    .iter()
                    .filter(|(_, b)| *b != 256)
                    .take(n)
                    .fold(0, |bits, (k, _)| bits | k.0),
            );
            println!(
                "static mask {} maximum {} native frames {} rate {}",
                mask.0,
                client.GetMaxDynamicObjectCount().unwrap_or(0),
                client.GetMaxFrameCount(raw).unwrap_or(0),
                { fmt.nSamplesPerSec }
            );
            let event = CreateEventW(None, false, false, None)?;
            let _owned = OwnedHandle::from_raw_handle(event.0);
            let mut request = SpatialAudioObjectRenderStreamActivationParams {
                EventHandle: event,
                ObjectFormat: raw,
                StaticObjectTypeMask: mask,
                ..Default::default()
            };
            let mut params = PROPVARIANT::default();
            let v = &mut *params.Anonymous.Anonymous;
            v.vt = VT_BLOB;
            v.Anonymous.blob.cbSize = size_of_val(&request) as u32;
            v.Anonymous.blob.pBlobData = (&raw mut request).cast();
            request.MinDynamicObjectCount = 1;
            request.MaxDynamicObjectCount = 2;
            assert!(open(&device, &params, || Ok(0))?.is_none());
            request.MinDynamicObjectCount = 0;
            assert!(open(&device, &params, || Ok(1))?.is_none());
            assert!(open(&device, &params, || Err(E_FAIL.into()))?.is_none());
            if client.GetMaxDynamicObjectCount() != Ok(0) {
                request.MaxDynamicObjectCount = 0;
            }
            std::hint::black_box(&request);
            let stream = open(&device, &params, || client.GetMaxDynamicObjectCount())?
                .expect("host mask should use the buffered renderer");

            for _ in 0..4 {
                for _ in 0..LIMIT {
                    let (mut a, mut f) = (0, 0);
                    stream.BeginUpdatingAudioObjects(&mut a, &mut f)?;
                    assert_eq!(f, FRAMES);
                    stream.EndUpdatingAudioObjects()?;
                }
                stream.Stop()?;
                stream.Reset()?;
            }
        }
        CoTaskMemFree(Some(raw.cast()));
    }
    Ok(())
}

/// The real output and its worker, fed silence by a mixer like the title's:
/// time critical, a millisecond of work a block. Then the same while more
/// threads than this Mac has cores work at the priorities of the title's
/// frame threads, in bursts of 40 ms and in bursts longer than the output
/// lasts. At last the control, a mixer below them all in the longer ones,
/// which has to run dry, or nothing was tested.
#[test]
#[ignore = "plays silence on the real output for 17 s and keeps every core busy; tools/macos/tests/sound-load.sh runs it"]
fn the_sound_holds_out_while_every_core_is_busy() -> Result<()> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use windows::Win32::System::Threading::{
        CreateEventW, THREAD_PRIORITY, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_LOWEST, THREAD_PRIORITY_TIME_CRITICAL,
        WaitForSingleObject,
    };
    assert!(report::on(), "VICTORY_AUDIO_REPORT=1 counts");
    static BURST_MS: AtomicU64 = AtomicU64::new(0);
    static OVER: AtomicBool = AtomicBool::new(false);
    let own = |p: THREAD_PRIORITY| {
        // SAFETY: the pseudo-handle refers to the calling thread.
        unsafe { SetThreadPriority(GetCurrentThread(), p) }.unwrap();
    };
    let spin = |d: Duration| {
        let from = Instant::now();
        while from.elapsed() < d {
            std::hint::spin_loop();
        }
    };
    let load: Vec<_> = (0..14)
        .map(|n| {
            std::thread::spawn(move || {
                own(if n % 2 == 0 { THREAD_PRIORITY_HIGHEST } else { THREAD_PRIORITY_ABOVE_NORMAL });
                while !OVER.load(Relaxed) {
                    spin(Duration::from_millis(BURST_MS.load(Relaxed)));
                    std::thread::sleep(Duration::from_millis(20));
                }
            })
        })
        .collect();
    let mut lines = Vec::new();
    // SAFETY: the apartment is balanced after every interface is dropped; the event, format and parameters outlive the calls.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: ISpatialAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let raw = client.GetSupportedAudioObjectFormatEnumerator()?.GetFormat(0)?;
            let event = CreateEventW(None, false, false, None)?;
            let _owned = OwnedHandle::from_raw_handle(event.0);
            let kinds = [AudioObjectType_FrontLeft, AudioObjectType_FrontRight];
            let mut request = SpatialAudioObjectRenderStreamActivationParams {
                EventHandle: event,
                ObjectFormat: raw,
                StaticObjectTypeMask: AudioObjectType(kinds[0].0 | kinds[1].0),
                ..Default::default()
            };
            let mut params = PROPVARIANT::default();
            let v = &mut *params.Anonymous.Anonymous;
            v.vt = VT_BLOB;
            v.Anonymous.blob.cbSize = size_of_val(&request) as u32;
            v.Anonymous.blob.pBlobData = (&raw mut request).cast();
            let stream = open(&device, &params, || Ok(0))?.expect("the buffered output");
            let planes = [stream.ActivateSpatialAudioObject(kinds[0])?, stream.ActivateSpatialAudioObject(kinds[1])?];
            stream.Start()?;
            for (what, seconds, burst, priority) in [
                ("first", 1, 0, THREAD_PRIORITY_TIME_CRITICAL),
                ("quiet", 3, 0, THREAD_PRIORITY_TIME_CRITICAL),
                ("busy", 5, 40, THREAD_PRIORITY_TIME_CRITICAL),
                ("long bursts", 5, 150, THREAD_PRIORITY_TIME_CRITICAL),
                ("control", 3, 150, THREAD_PRIORITY_LOWEST),
            ] {
                BURST_MS.store(burst, Relaxed);
                own(priority);
                let from = Instant::now();
                while from.elapsed() < Duration::from_secs(seconds) {
                    WaitForSingleObject(event, 50);
                    let (mut available, mut frames) = (0, 0);
                    if stream.BeginUpdatingAudioObjects(&mut available, &mut frames).is_err() {
                        continue;
                    }
                    for plane in &planes {
                        let (mut out, mut length) = (std::ptr::null_mut(), 0);
                        plane.GetBuffer(&mut out, &mut length)?;
                        std::ptr::write_bytes(out, 0, length as usize);
                    }
                    spin(Duration::from_millis(1));
                    stream.EndUpdatingAudioObjects()?;
                }
                let line = report::COUNTS.take().expect("something played");
                println!("sound-load: {what}: {line}");
                lines.push(line);
            }
            stream.Stop()?;
            CoTaskMemFree(Some(raw.cast()));
        }
        CoUninitialize();
    }
    OVER.store(true, Relaxed);
    for thread in load {
        thread.join().unwrap();
    }
    assert!(lines[4].dry > 0, "the load kept nothing from its core, so nothing was tested");
    assert_eq!((lines[1].dry, lines[2].dry, lines[3].dry), (0, 0, 0), "the sound ran dry");
    Ok(())
}
