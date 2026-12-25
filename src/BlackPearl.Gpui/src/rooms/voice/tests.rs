use super::processing::power;
use super::*;

fn tone() -> Frame {
    std::array::from_fn(|i| (std::f32::consts::TAU * 200. * i as f32 / RATE as f32).sin() * 0.05)
}

#[test]
fn resampler_produces_exact_frames_and_rejects_nonfinite_samples() {
    for rate in [8000, 16000, 22050, 44100, 48000, 96000] {
        let mut framer = Framer::default();
        let mut count = 0;
        for i in 0..rate {
            framer.push(if i % 4 == 0 { f32::NAN } else { 1.5 }, rate, |frame| {
                count += 1;
                assert!(frame.iter().all(|x| (0.0..=1.0).contains(x)));
            });
        }
        assert_eq!(count, 50, "at {rate} Hz");
    }
}

#[test]
fn echo_removes_a_delayed_copy_and_preserves_a_different_signal() {
    let (tx, mut echo) = Echo::new();
    let mut seed = 0x5EED_u32;
    let reference: Frame = std::array::from_fn(|_| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed as f32 / u32::MAX as f32 - 0.5) * 0.4
    });
    tx.send(reference).unwrap();
    tx.send([0.; FRAME]).unwrap();
    let mut mic = reference.map(|s| s * 0.45);
    echo.subtract(&mut mic, Processing::Standard);
    assert!(power(&mic) < 1e-8);
    let mut local = tone();
    echo.subtract(&mut local, Processing::Light);
    assert_eq!(local, tone());
    let mut untouched = reference;
    echo.subtract(&mut untouched, Processing::Off);
    assert_eq!(untouched, reference);
}

#[test]
fn pitch_gate_ignores_isolated_impulse_sends_preroll_and_closes_once_on_mute() {
    check_gate(Processing::Light, 24, 6);
}

#[test]
fn pitch_gate_recovers_a_sustained_hum_after_measuring_room_noise() {
    // DeepFilter removes the pure 200 Hz tone. VoiceGuard can restore a
    // sustained voiced hum after a quiet half-second and 12 voiced blocks,
    // with three consecutive lost blocks to confirm recovery.
    check_gate(Processing::Standard, 60, 8);
}

fn check_gate(mode: Processing, background: usize, voiced: usize) {
    let mut input = Capture::new().unwrap();
    // The portable detector recognizes periodic tones. Silero deliberately
    // rejects a pure 200 Hz sine, so exercise it with synthetic vowels below.
    input.processor.use_pitch_detector(mode);
    let mut packets = Vec::new();
    let mut state = Transmit {
        mode,
        ..Default::default()
    };
    for i in 0..background {
        let mut impulse = [0.; FRAME];
        if i == 10 {
            impulse[0] = 1.;
        }
        input.frame(impulse, state, |packet| packets.push(packet.to_vec()));
    }
    assert!(packets.is_empty());
    for _ in 0..voiced {
        input.frame(tone(), state, |p| packets.push(p.to_vec()));
    }
    assert!(packets.len() >= 16);
    for pair in packets.windows(2) {
        let seq = |p: &[u8]| u16::from_le_bytes([p[2], p[3]]);
        assert_eq!(seq(&pair[0]).wrapping_add(1), seq(&pair[1]));
    }
    let count = packets.len();
    state.muted = true;
    for _ in 0..5 {
        input.frame(tone(), state, |p| packets.push(p.to_vec()));
    }
    assert_eq!(packets.len(), count + 1);
    assert_eq!(packets.last().unwrap()[4], END);
    state.muted = false;
    state.always = true;
    input.frame([0.; FRAME], state, |p| packets.push(p.to_vec()));
    assert_eq!(packets.last().unwrap()[4], SILENT);
}

#[test]
fn opus_mixer_orders_wrapping_sequences_ignores_duplicates_and_scales_peers() {
    let mut capture = Capture::new().unwrap();
    let state = Transmit {
        ptt: true,
        held: true,
        mode: Processing::Off,
        ..Default::default()
    };
    let mut frames = Vec::new();
    for sequence in [65534u16, 65535, 0, 1, 2] {
        capture.frame(tone(), state, |packet| {
            let mut data = packet.to_vec();
            data[2..4].copy_from_slice(&sequence.to_le_bytes());
            frames.push(data);
        });
    }
    let shared = Shared::default();
    let mut mix = mix::Mix::default();
    mix.receive(2, &[1; 5], &shared);
    mix.receive(0, &frames[0], &shared);
    assert_eq!(shared.spoken[2].load(Ordering::Relaxed), 0);
    for n in [1, 0, 1, 2, 3, 4] {
        mix.receive(2, &frames[n], &shared);
    }
    assert_ne!(shared.spoken[2].load(Ordering::Relaxed), 0);
    let samples: Vec<_> = (0..FRAME * 2).map(|_| mix.pull(RATE, &shared)).collect();
    assert!(power(&samples) > 1e-6);
    shared.gains[2].store(0, Ordering::Relaxed);
    assert!((0..FRAME).all(|_| mix.pull(RATE, &shared) == 0.));
    mix.forget(2);
    assert!((0..FRAME).all(|_| mix.pull(RATE, &shared) == 0.));
}

// The loudest return is only part of the room response. Include an inverted
// reflection, a quieter late tail, and an unrelated local voice over both.
#[test]
fn long_room_response_is_removed_without_muting_simultaneous_speech() {
    let (tx, mut echo) = Echo::new();
    let mut seed = 0xCAFE_u32;
    let samples: Vec<f32> = (0..FRAME * 300)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed as f32 / u32::MAX as f32 - 0.5) * 0.4
        })
        .collect();
    let mut before = 0.;
    let mut after = 0.;
    let mut spoken = 0.;
    let mut error = 0.;
    for (n, frame) in samples.as_chunks::<FRAME>().0.iter().enumerate() {
        tx.send(*frame).unwrap();
        let local = if n >= 292 { tone() } else { [0.; FRAME] };
        let mut mic: Frame = std::array::from_fn(|i| {
            let mut value = local[i];
            for (delay, gain) in [
                (2140, 0.45),
                (2690, 0.27),
                (3660, -0.19),
                (6260, 0.12),
                (10555, 0.09),
            ] {
                if let Some(at) = (n * FRAME + i).checked_sub(delay) {
                    value += gain * samples[at];
                }
            }
            value
        });
        if (260..292).contains(&n) {
            before += power(&mic);
        }
        echo.subtract(&mut mic, Processing::Standard);
        if (260..292).contains(&n) {
            after += power(&mic);
        }
        if n >= 292 {
            spoken += power(&local);
            for (sample, own) in mic.iter_mut().zip(local) {
                *sample -= own;
            }
            error += power(&mic);
        }
    }
    let reduction = 10. * (before / after).log10();
    let preserved = 10. * (spoken / error).log10();
    assert!(
        reduction > 18. && preserved > 12.,
        "echo reduction {reduction} dB, near voice to error {preserved} dB"
    );
}

// Short synthetic syllables. A changing glottal pulse train excites three
// vocal-tract resonances. No recorded speech or microphone is used.
pub(crate) fn synthetic_voice() -> Vec<Frame> {
    let mut phase = 0_f32;
    let mut seed = 4269u32;
    let mut filters = [[0_f32; 2]; 3];
    let mut spoken = vec![];
    for [f1, f2, f3] in [
        [730., 1090., 2440.],
        [410., 2080., 2680.],
        [300., 870., 2240.],
        [640., 1400., 2530.],
    ] {
        for n in 0..13 {
            let frame = std::array::from_fn(|i| {
                let t = (n * FRAME + i) as f32 / (13 * FRAME) as f32;
                let pitch = 120. + 40. * (std::f32::consts::PI * t).sin() - 18. * t;
                phase = (phase + pitch / RATE as f32).fract();
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let breath = (seed as f32 / u32::MAX as f32 - 0.5) * 0.02;
                let pulse = if phase < 0.45 {
                    (std::f32::consts::TAU * phase / 0.45).sin()
                } else {
                    0.
                };
                let excitation = pulse + breath;
                let mut value = 0.;
                let blend = (t * 5.).min(1.);
                for ((freq, weight, width), state) in [
                    (350. + (f1 - 350.) * blend, 1., 80.),
                    (1500. + (f2 - 1500.) * blend, 0.7, 100.),
                    (2400. + (f3 - 2400.) * blend, 0.5, 120.),
                ]
                .into_iter()
                .zip(&mut filters)
                {
                    let a = (-std::f32::consts::PI * width / RATE as f32).exp();
                    let w = std::f32::consts::TAU * freq / RATE as f32;
                    let v = excitation * w.sin() + 2. * a * w.cos() * state[0] - a * a * state[1];
                    *state = [v, state[0]];
                    value += weight * v;
                }
                let envelope = (std::f32::consts::PI * t).sin().max(0.).sqrt();
                (value * 0.006 * envelope).clamp(-1., 1.)
            });
            spoken.push(frame);
        }
    }
    spoken
}

#[test]
fn staged_silero_sends_synthetic_vowels_and_releases_the_gate() {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    if !dir.join("Models/silero_vad.onnx").is_file()
        || !dir
            .join(libloading::library_filename("onnxruntime"))
            .is_file()
    {
        return;
    }
    let voice = synthetic_voice();
    for mode in [Processing::Off, Processing::Light, Processing::Standard] {
        let mut input = Capture::new().unwrap();
        let mut flags = Vec::new();
        let state = Transmit {
            mode,
            ..Default::default()
        };
        for n in 0..40 {
            let mut frame = [0.; FRAME];
            if n == 10 {
                frame[55] = 0.8;
            }
            input.frame(frame, state, |p| flags.push(p[4]));
        }
        assert!(flags.is_empty(), "{mode:?} opened on a knock");
        let mut voiced = 0;
        for &frame in &voice {
            let (speech, _) = input.frame(frame, state, |p| flags.push(p[4]));
            voiced += usize::from(speech);
        }
        println!(
            "Silero, {mode:?}: {voiced}/{} synthetic vowel frames classified as speech",
            voice.len()
        );
        assert!(voiced > voice.len() / 2);
        assert!(
            flags.len() > voice.len(),
            "the pre-roll must cover the start of the voice"
        );
        assert_eq!(input.processor.learned().is_some(), mode != Processing::Off);
        for _ in 0..120 {
            input.frame([0.; FRAME], state, |p| flags.push(p[4]));
        }
        assert_eq!(flags.iter().filter(|&&x| x == END).count(), 1);
        assert_eq!(flags.last(), Some(&END));
    }
}
