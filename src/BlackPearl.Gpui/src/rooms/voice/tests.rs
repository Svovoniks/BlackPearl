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
    echo.process(&mut mic, Processing::Standard);
    assert!(power(&mic) < 1e-8);
    let mut local = tone();
    echo.process(&mut local, Processing::Light);
    assert_eq!(local, tone());
    let mut untouched = reference;
    echo.process(&mut untouched, Processing::Off);
    assert_eq!(untouched, reference);
}

#[test]
fn gate_ignores_isolated_impulse_sends_preroll_and_closes_once_on_mute() {
    check_gate(Processing::Light, 24, 6);
}

#[test]
fn standard_gate_recovers_a_sustained_hum_after_measuring_room_noise() {
    // DeepFilter removes the pure 200 Hz tone. VoiceGuard can restore a
    // sustained voiced hum after a quiet half-second and 12 voiced blocks,
    // with three consecutive lost blocks to confirm recovery.
    check_gate(Processing::Standard, 60, 8);
}

fn check_gate(mode: Processing, background: usize, voiced: usize) {
    let mut input = Capture::new().unwrap();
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
        echo.process(&mut mic, Processing::Standard);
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
