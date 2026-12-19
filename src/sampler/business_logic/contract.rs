use super::*;
use PlaybackCommand::{
    ApplyChanges, CountIn, Jump, Pause, SetGuideEnabled, SetMuted, SetVolume, Start, Stop,
    ToggleTrack,
};
use SamplerCommand::{
    ClickSetMode, GuideSetLoop, GuideSwitch, PadSetAttackMs, PadSetBrightness, PadSetReleaseMs,
    Playback, SetBpm, SetKey, SetMeter, TrackSwitch,
};

const SELECT_GUIDE: SamplerCommand = GuideSwitch(Some(GUIDE));
const SELECT_TRACK: SamplerCommand = TrackSwitch(Some(SONG_ID));
const SECTIONS: &[(&str, u32)] = &[("VERSE--A 2", 3), ("chorus", 2), ("unknown", 1)];

fn jump(index: usize) -> PlaybackCommand {
    Jump(SectionJump {
        index,
        looping: false,
    })
}

fn tempo(value: f64) -> SamplerCommand {
    SetBpm(Bpm::new(value).unwrap())
}

fn impulses(frames: &[Frame], bus: usize) -> Vec<(usize, f32)> {
    frames
        .iter()
        .enumerate()
        .filter_map(|(i, f)| (f[bus][0] != 0.0).then_some((i, f[bus][0])))
        .collect()
}

fn numbers(first: u8) -> Vec<(usize, f32)> {
    [first, 2, 3, 4]
        .into_iter()
        .enumerate()
        .map(|(i, n)| (i * 2 * PULSE, f32::from(n) / 16.0))
        .collect()
}

fn section(engine: &Engine) -> (usize, u32, bool) {
    let position = engine.sampler.snapshot().section.unwrap();
    (position.index, position.bar, position.looping)
}

#[test]
fn pulse_grid_and_last_pending_settings_win_at_the_downbeat() {
    let mut e = fixture(&[], 1, 0);
    e.sampler.playback(Start).unwrap();
    let mut first = e.render(128);
    for message in [
        tempo(90.0),
        tempo(240.0),
        SetMeter(Meter::SixEight),
        ClickSetMode(ClickMode::Soft),
        ClickSetMode(ClickMode::Weighted),
    ] {
        e.sampler.send(message).unwrap();
    }
    first.extend(e.render(BAR - 128));
    assert_eq!(e.sampler.snapshot().bpm.value(), 120.0);
    assert_eq!(e.sampler.snapshot().meter, Meter::FourFour);
    assert_eq!(
        impulses(&first, 0),
        (0..8)
            .map(|i| (i * PULSE, if i % 2 == 0 { 1.0 } else { 0.25 }))
            .collect::<Vec<_>>()
    );
    let next = e.render(36_096);
    assert_eq!(e.sampler.snapshot().bpm.value(), 240.0);
    assert_eq!(
        impulses(&next, 0),
        vec![
            (0, 1.0),
            (6000, 0.25),
            (12000, 0.25),
            (18000, 1.0),
            (24000, 0.25),
            (30000, 0.25),
            (36000, 1.0)
        ]
    );
    assert_eq!(next[0][0], [1.0, 0.5]);
    assert_eq!(next[6000][0], [0.25, 0.125]);
}

#[test]
fn fractional_intervals_do_not_accumulate_rounding_drift() {
    let mut e = fixture(&[], 1, 0);
    e.sampler.send(tempo(137.0)).unwrap();
    e.sampler.playback(Start).unwrap();
    let pulses = impulses(&e.render(BAR * 4), 0);
    assert_eq!(pulses.len(), 37);
    for (i, (frame, _)) in pulses.into_iter().enumerate() {
        assert_eq!(frame, (i as f64 * 1_440_000.0 / 137.0).round() as usize);
    }
}

#[test]
fn linked_guide_announces_each_destination_one_bar_early_and_leaves_a_tail() {
    let mut e = fixture(SECTIONS, 8, 0);
    e.sampler.send(SELECT_GUIDE).unwrap();
    e.sampler.playback(Start).unwrap();
    assert_eq!(
        e.sampler.snapshot().pending_track,
        PendingSwitch::Start(SONG_ID)
    );
    let opening = e.render(BAR);
    assert_eq!(e.sampler.snapshot().pending_track, PendingSwitch::None);
    assert_eq!(e.sampler.snapshot().phase.unwrap(), TrackPhase::CountIn);
    assert!(impulses(&opening, 2).is_empty());
    assert_eq!(impulses(&opening, 1), numbers(8));
    for (i, (index, bar, title)) in [
        (0, 0, None),
        (0, 1, None),
        (0, 2, Some(9)),
        (1, 0, None),
        (1, 1, Some(1)),
        (2, 0, None),
    ]
    .into_iter()
    .enumerate()
    {
        let frames = e.render(BAR);
        assert_eq!(section(&e), (index, bar + 1, false));
        let level = (i + 1) as f32 / 16.0;
        assert!(frames.iter().all(|f| f[2] == [level, -level]));
        assert_eq!(impulses(&frames, 1), title.map(numbers).unwrap_or_default());
    }
    let tail = e.render(128);
    assert_eq!(tail[0][2], [7.0 / 16.0, -7.0 / 16.0]);
    assert_eq!(e.sampler.snapshot().phase.unwrap(), TrackPhase::Tail);
    let mut expected = vec![SamplerEvent::Playing];
    expected.extend([0, 1, 2].map(|index| SamplerEvent::SectionChanged {
        id: section_id(index),
    }));
    expected.push(SamplerEvent::SectionCleared);
    assert_eq!(e.events(), expected);
}

#[test]
fn muted_guide_keeps_arrangement_and_muted_track_keeps_time() {
    let mut e = fixture(SECTIONS, 5, 0);
    for message in [
        Playback(SetGuideEnabled(false)),
        SELECT_GUIDE,
        Playback(Start),
    ] {
        e.sampler.send(message).unwrap();
    }
    let opening = e.render(BAR);
    assert!(impulses(&opening, 1).is_empty() && impulses(&opening, 2).is_empty());
    e.sampler.playback(SetMuted(Bus::Track, true)).unwrap();
    assert!(impulses(&e.render(BAR), 2).is_empty());
    assert_eq!(section(&e), (0, 1, false));
    e.sampler.playback(SetGuideEnabled(true)).unwrap();
    e.sampler.playback(SetMuted(Bus::Track, false)).unwrap();
    assert_eq!(e.render(BAR)[0][2][0], 2.0 / 16.0);
    assert_eq!(impulses(&e.render(BAR), 1), numbers(9));
}

#[test]
fn jump_replaces_earlier_request_seeks_linked_audio_and_exits_loop() {
    let mut e = fixture(SECTIONS, 7, 0);
    for m in [SELECT_GUIDE, Playback(Start), GuideSetLoop(true)] {
        e.sampler.send(m).unwrap();
    }
    e.render(2 * BAR);
    assert_eq!(section(&e), (0, 1, true));
    e.events();
    e.sampler.playback(jump(2)).unwrap();
    e.sampler.playback(jump(1)).unwrap();
    assert_eq!(section(&e), (0, 1, true));
    assert!(impulses(&e.render(BAR), 1).is_empty());
    let last = e.render(BAR);
    assert_eq!(impulses(&last, 1), numbers(9));
    assert!(last.iter().all(|f| f[2][0] == 3.0 / 16.0));
    assert_eq!(section(&e), (0, 3, true));
    assert!(e.events().is_empty());

    let jumped = e.render(BAR);
    assert_eq!(section(&e), (1, 1, false));
    assert!(impulses(&jumped, 1).is_empty());
    assert_eq!(jumped[0][2][0], 4.0 / 16.0);

    assert_eq!(jumped[239][2][0], 4.0 / 16.0);
    assert_eq!(
        e.events(),
        vec![
            SamplerEvent::SectionJumped { index: 1 },
            SamplerEvent::SectionChanged { id: section_id(1) }
        ]
    );
    e.sampler.send(GuideSwitch(None)).unwrap();
    let cleared = e.render(BAR);
    assert!(e.sampler.snapshot().phase.is_none());
    assert!(impulses(&cleared, 2).is_empty() && impulses(&cleared, 1).is_empty());
    assert_eq!(e.events(), vec![SamplerEvent::SectionCleared]);
}

#[test]
fn late_loop_targets_the_announced_section_and_repeats_its_audio() {
    let mut e = fixture(SECTIONS, 7, 0);
    e.sampler.send(SELECT_GUIDE).unwrap();
    e.sampler.playback(Start).unwrap();
    e.render(3 * BAR);
    e.sampler.send(GuideSetLoop(true)).unwrap();
    assert_eq!(impulses(&e.render(BAR), 1), numbers(9));
    assert_eq!(section(&e), (0, 3, false));
    e.render(BAR);
    assert_eq!(section(&e), (1, 1, true));
    assert_eq!(impulses(&e.render(BAR), 1), numbers(9));
    e.events();
    assert_eq!(e.render(BAR)[500][2][0], 4.0 / 16.0);
    assert_eq!(section(&e), (1, 1, true));
    assert!(e.events().is_empty());
    e.sampler.send(GuideSetLoop(false)).unwrap();
    assert_eq!(impulses(&e.render(BAR), 1), numbers(1));
    e.render(128);
    assert_eq!(section(&e), (2, 1, false));
}

#[test]
fn manual_count_overrides_automatic_and_anchored_title_is_not_replayed() {
    let mut e = fixture(SECTIONS, 5, 0);
    for m in [
        SELECT_GUIDE,
        Playback(Start),
        Playback(CountIn(None)),
        Playback(CountIn(Some(PICKUP))),
    ] {
        e.sampler.send(m).unwrap();
    }
    let opening = e.render(BAR);
    assert_eq!(opening[BAR - 66][1], [0.0; 2]);
    assert!(opening[BAR - 65..].iter().all(|f| f[1] == [10.0 / 16.0; 2]));
    let next = e.render(BAR);
    assert!(next[..64].iter().all(|f| f[1] == [10.0 / 16.0; 2]));
    assert_eq!(next[64][1], [0.0; 2]);
    assert_eq!(impulses(&next, 1)[64..], numbers(1)[1..]);
    e.render(BAR);
    e.sampler.playback(CountIn(None)).unwrap();
    assert_eq!(impulses(&e.render(BAR), 1), numbers(1));
    assert_eq!(section(&e), (0, 3, false));
}

#[test]
fn long_pickup_defers_manual_count_and_preserves_source_intro() {
    let mut e = fixture(SECTIONS, 5, BAR as i64 + 128);
    e.sampler.playback(Start).unwrap();
    e.render(BAR);
    e.sampler.playback(CountIn(None)).unwrap();
    e.sampler.send(SELECT_GUIDE).unwrap();
    let first = e.render(BAR);
    assert!(impulses(&first, 1).is_empty());
    assert_eq!(first[BAR - 129][2], [0.0; 2]);
    assert_eq!(first[BAR - 128][2][0], 1.0 / 16.0);
    let second = e.render(BAR);
    assert_eq!(impulses(&second, 1), numbers(1));
    assert_eq!(second[BAR - 128][2][0], 2.0 / 16.0);
    e.render(128);
    assert_eq!(section(&e), (0, 1, false));
}

#[test]
fn transport_is_idempotent_and_pause_completes_pending_stop() {
    let mut e = fixture(&[], 1, 0);
    assert_eq!(e.sampler.snapshot().transport, TransportState::Idle);
    for m in [Pause, Start, Start, Pause, Pause, Start, Stop] {
        e.sampler.playback(m).unwrap();
    }
    assert_eq!(e.sampler.snapshot().transport, TransportState::Playing);
    e.sampler.playback(Pause).unwrap();
    e.sampler.playback(Stop).unwrap();
    assert_eq!(e.sampler.snapshot().transport, TransportState::Stopped);
    assert_eq!(
        e.events(),
        vec![
            SamplerEvent::Playing,
            SamplerEvent::Paused,
            SamplerEvent::Playing,
            SamplerEvent::Paused,
            SamplerEvent::Stopped
        ]
    );
    for m in [
        Playback(Start),
        Playback(Pause),
        tempo(100.0),
        SELECT_TRACK,
        Playback(CountIn(None)),
    ] {
        assert_eq!(e.sampler.send(m), Err(SamplerError::Stopped));
    }
}

#[test]
fn coordinated_change_is_atomic_and_supersedes_a_plain_jump_only_on_success() {
    let mut e = fixture(SECTIONS, 7, 0);
    let change = BarChange {
        id: 42,
        transition: Transition {
            bpm: Some(Bpm::new(80.0).unwrap()),
            meter: Some(Meter::SixEight),
            track: PendingSwitch::Start(SONG_ID),
            guide: PendingSwitch::Start(GUIDE),
            ..Default::default()
        },
        click_mode: Some(ClickMode::Soft),
        section: Some(SectionJump {
            index: 9,
            looping: true,
        }),
    };
    e.sampler.playback(ApplyChanges(change)).unwrap();
    assert_eq!(
        e.sampler.playback(ApplyChanges(change)),
        Err(SamplerError::Busy)
    );
    e.sampler.send(SELECT_GUIDE).unwrap();
    e.sampler.playback(Start).unwrap();
    e.sampler.playback(jump(1)).unwrap();
    e.render(BAR);
    assert_eq!(e.events(), vec![SamplerEvent::Playing]);
    e.render(BAR);
    assert_eq!(e.sampler.snapshot().bpm.value(), 120.0);
    let mixer = e.sampler.snapshot();
    assert_eq!(
        (mixer.meter, mixer.click_mode),
        (Meter::FourFour, ClickMode::Weighted)
    );
    assert_eq!(section(&e), (1, 1, false));
    assert_eq!(
        e.events(),
        vec![
            SamplerEvent::NextBarSkipped {
                id: 42,
                reason: JumpError::UnknownSection
            },
            SamplerEvent::SectionJumped { index: 1 },
            SamplerEvent::SectionChanged { id: section_id(1) }
        ]
    );
    e.sampler.playback(jump(2)).unwrap();
    e.sampler.send(tempo(150.0)).unwrap();
    e.sampler
        .playback(ApplyChanges(BarChange {
            id: 43,
            section: Some(SectionJump {
                index: 0,
                looping: true,
            }),
            ..change
        }))
        .unwrap();
    let applied = e.render(128);
    assert_eq!(section(&e), (0, 1, true));
    assert_eq!(e.sampler.snapshot().bpm.value(), 80.0);
    assert_eq!(applied[0][0][0], 0.25);
    assert_eq!(e.sampler.snapshot().meter, Meter::SixEight);
    assert_eq!(
        e.events(),
        vec![
            SamplerEvent::SectionJumpSkipped {
                index: 2,
                reason: JumpError::Superseded
            },
            SamplerEvent::NextBarApplied { id: 43 },
            SamplerEvent::SectionChanged { id: section_id(0) }
        ]
    );
}

#[test]
fn invalid_commands_leave_previous_requests_intact() {
    let mut e = fixture(SECTIONS, 0, 0);
    e.sampler.send(tempo(20.0)).unwrap();
    e.sampler.send(tempo(400.0)).unwrap();
    e.sampler.send(SELECT_GUIDE).unwrap();
    assert_eq!(Bpm::new(f64::NAN), Err(SamplerError::InvalidBpm));
    for command in [
        tempo(19.99),
        tempo(400.01),
        GuideSwitch(Some(Uuid::nil())),
        Playback(CountIn(Some(Uuid::from_u128(199)))),
        Playback(ApplyChanges(BarChange {
            transition: Transition {
                track: PendingSwitch::Stop,
                guide: PendingSwitch::Stop,
                ..Default::default()
            },
            section: Some(SectionJump {
                index: 0,
                looping: false,
            }),
            ..Default::default()
        })),
    ] {
        assert!(e.sampler.send(command).is_err());
    }
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        e.sampler.playback(jump(usize::MAX)),
        Err(SamplerError::InvalidParameter)
    );
    e.sampler.playback(Start).unwrap();
    e.render(128);
    assert_eq!(e.sampler.snapshot().bpm.value(), 400.0);
    assert_eq!(e.sampler.snapshot().current_guide, Some(GUIDE));
}

#[test]
fn missing_selection_reports_skip_and_an_unlinked_guide_can_jump_in_silence() {
    let mut e = fixture(SECTIONS, 0, 0);
    e.sampler.playback(Start).unwrap();
    e.sampler.playback(jump(0)).unwrap();
    e.render(2 * BAR);
    assert_eq!(
        e.events(),
        vec![
            SamplerEvent::Playing,
            SamplerEvent::SectionJumpSkipped {
                index: 0,
                reason: JumpError::NoGuide
            }
        ]
    );
    e.sampler.send(SELECT_GUIDE).unwrap();
    e.sampler.playback(jump(1)).unwrap();
    let bar = e.render(BAR);
    assert_eq!(impulses(&bar, 1), numbers(9));
    assert!(impulses(&bar, 2).is_empty());
    assert_eq!(section(&e), (1, 1, false));
}

#[test]
fn audio_end_does_not_prevent_later_sections_or_seeking_back() {
    let mut e = fixture(SECTIONS, 1, 0);
    e.sampler.send(SELECT_GUIDE).unwrap();
    e.sampler.playback(Start).unwrap();
    e.render(4 * BAR);
    let silent = e.render(BAR);
    assert!(impulses(&silent, 2).is_empty());
    assert_eq!(section(&e), (1, 1, false));
    e.sampler.playback(jump(0)).unwrap();
    let last = e.render(BAR);
    assert!(impulses(&last, 2).is_empty());
    assert_eq!(impulses(&last, 1), numbers(8));

    let restart = e.render(BAR);
    assert_eq!(restart[239][2][0], 1.0 / 16.0);
    assert_eq!(section(&e), (0, 1, false));
    e.render(6 * BAR);
    assert_eq!(e.sampler.snapshot().phase.unwrap(), TrackPhase::Finished);
    e.sampler.playback(ToggleTrack).unwrap();
    assert_eq!(impulses(&e.render(BAR), 1), numbers(8));
}

#[test]
fn toggle_parity_and_selection_do_not_start_transport() {
    let mut e = fixture(&[], 2, 128);
    for m in [
        Playback(SetGuideEnabled(false)),
        SELECT_TRACK,
        Playback(ToggleTrack),
        Playback(ToggleTrack),
    ] {
        e.sampler.send(m).unwrap();
    }
    assert_eq!(e.sampler.snapshot().transport, TransportState::Idle);
    assert!(!e.sampler.snapshot().track_toggle_pending);
    e.sampler.playback(Start).unwrap();
    let first = e.render(BAR);
    assert!(first.iter().all(|f| f[2][0] == 1.0 / 16.0));
    e.sampler.send(SELECT_TRACK).unwrap();
    e.sampler.playback(ToggleTrack).unwrap();
    assert!(e.sampler.snapshot().track_toggle_pending);
    assert!(impulses(&e.render(BAR), 2).is_empty());
    e.sampler.playback(ToggleTrack).unwrap();
    assert_eq!(e.render(128)[0][2][0], 1.0 / 16.0);
}

#[test]
fn coordinated_start_mutes_now_and_commits_tempo_meter_and_audibility_together() {
    let mut e = fixture(&[], 4, 0);
    let play = PlaybackCommand::Launch(Launch {
        guide: None,
        track: SONG_ID,
        key: Key::D,
        bpm: Bpm::new(90.0).unwrap(),
        meter: Meter::SixEight,
        audible: true,
        guide_count_in: true,
    });
    e.sampler.playback(SetGuideEnabled(false)).unwrap();
    e.sampler.send(SELECT_TRACK).unwrap();
    e.sampler.playback(Start).unwrap();
    assert_ne!(e.render(128)[0][2][0], 0.0);
    e.sampler.playback(Pause).unwrap();
    e.sampler.playback(play).unwrap();
    assert_eq!(e.sampler.snapshot().transport, TransportState::Playing);
    assert_eq!(e.sampler.snapshot().bpm.value(), 120.0);
    assert!(e.sampler.snapshot().muted[Bus::Track as usize]);
    assert_eq!(e.sampler.playback(play), Err(SamplerError::Busy));
    assert!(impulses(&e.render(BAR - 128), 2).is_empty());
    assert_eq!(e.sampler.snapshot().key, Key::D);
    e.render(128);
    let status = e.sampler.snapshot();
    assert_eq!(status.bpm.value(), 90.0);
    assert_eq!(status.meter, Meter::SixEight);
    assert!(!status.muted[Bus::Track as usize]);
    assert!(!status.guide_enabled);
    assert_eq!(status.phase.unwrap(), TrackPhase::CountIn);
}

#[test]
fn canceling_a_title_stops_its_preroll_and_restores_one() {
    let mut e = fixture(&[], 1, 0);
    e.sampler.send(tempo(240.0)).unwrap();
    e.sampler.send(SetMeter(Meter::SixEight)).unwrap();
    e.sampler.playback(CountIn(Some(PICKUP))).unwrap();
    e.sampler.playback(Start).unwrap();
    let before = e.render(35_968);
    assert_eq!(before.last().unwrap()[1], [0.625; 2]);
    e.sampler.playback(CountIn(None)).unwrap();
    let after = e.render(128);
    assert_eq!(impulses(&after, 1), vec![(32, 1.0 / 16.0)]);
}

fn rms(frames: &[[f32; 2]]) -> f32 {
    (frames
        .iter()
        .map(|[l, r]| {
            assert!((l + r).abs() < 0.00001);
            l * l
        })
        .sum::<f32>()
        / frames.len() as f32)
        .sqrt()
}

#[test]
fn pad_attack_and_stop_follow_smooth_curves_then_drain_the_filter_tail() {
    let mut pad = pad_fixture();
    let initial = pad.snapshot();
    assert_eq!(
        (initial.pad_attack_ms, initial.pad_release_ms),
        (5039.0, 5039.0)
    );
    assert_eq!(
        (initial.gain_db[Bus::Pad as usize], initial.pad_brightness),
        (0.0, 1.0)
    );
    assert_eq!(
        (initial.current_pad, initial.key),
        (Some(TONE_PAD), Key::Fs)
    );
    assert!(!initial.pad_active && !initial.pad_playing);
    assert_eq!(pad_frame(&mut pad), [0.0; 2]);
    pad.pad_set_attack_ms(100.0);
    pad.pad_set_release_ms(200.0);
    pad.pad_set_active(true);
    let attack: Vec<_> = (0..9600).map(|_| pad_frame(&mut pad)).collect();
    let full = rms(&attack[7200..]);
    assert!(full > 0.01);
    pad.pad_set_active(false);
    let status = pad.snapshot();
    assert!(!status.pad_playing && status.pad_active);
    let release: Vec<_> = (0..9600)
        .map(|i| {
            if i == 2400 {
                pad.pad_set_active(false);
            }
            pad_frame(&mut pad)
        })
        .collect();
    for (i, target) in [(1, 0.15625), (2, 0.5), (3, 0.84375)] {
        let up = rms(&attack[i * 1200 - 48..i * 1200 + 48]) / full;
        let down = rms(&release[i * 2400 - 48..i * 2400 + 48]) / full;
        assert!((up - target).abs() < 0.02, "attack {up}");
        assert!((down - (1.0 - target)).abs() < 0.02, "release {down}");
    }
    assert!(pad.snapshot().pad_active);
    for _ in 0..48000 {
        pad_frame(&mut pad);
    }
    assert!(!pad.snapshot().pad_active);
    assert!(pad_frame(&mut pad)[0].abs() < 1e-7);
}

#[test]
fn pad_change_crossfades_to_silence_and_restart_keeps_selection() {
    let mut pad = pad_fixture();
    pad.pad_set_attack_ms(0.0);
    pad.pad_set_release_ms(100.0);
    pad.pad_set_active(!pad.pad_active());
    let started: Vec<_> = (0..4800).map(|_| pad_frame(&mut pad)).collect();
    let full = rms(&started[2400..]);
    assert!(full > 0.01);
    assert!(rms(&started[..48]) < 0.2 * full);
    assert!(rms(&started[240..480]) > 0.9 * full);
    pad.pad_select(SILENT_PAD).unwrap();
    let changed: Vec<_> = (0..6000).map(|_| pad_frame(&mut pad)).collect();
    assert!((rms(&changed[2352..2448]) / full - 0.5).abs() < 0.02);
    assert!(rms(&changed[5280..]) < 0.001 * full);
    assert!(pad.snapshot().pad_playing);
    pad.pad_set_active(!pad.pad_active());
    pad.pad_select(TONE_PAD).unwrap();
    pad.set_key(Key::G);
    pad.pad_set_brightness(-1.0);
    assert_eq!(pad.snapshot().pad_brightness, 0.0);
    pad.pad_set_brightness(2.0);
    assert_eq!(pad.snapshot().pad_brightness, 1.0);
    assert!(!pad.snapshot().pad_playing);
    pad.pad_set_active(!pad.pad_active());
    let restarted: Vec<_> = (0..4800).map(|_| pad_frame(&mut pad)).collect();
    assert!(rms(&restarted[2400..]) > 0.01);
    let status = pad.snapshot();
    assert_eq!((status.current_pad, status.key), (Some(TONE_PAD), Key::G));
}

#[test]
fn pad_invalid_parameters_are_rejected_before_render() {
    let mut sampler = Sampler::new();
    for value in [-1.0, f32::NAN, f32::INFINITY] {
        assert!(sampler.send(PadSetAttackMs(value)).is_err());
        assert!(sampler.send(PadSetReleaseMs(value)).is_err());
        assert!(sampler.playback(SetVolume(Bus::Pad, value)).is_err());
    }
    assert!(sampler.playback(SetVolume(Bus::Pad, 1.01)).is_err());
    assert!(sampler.send(PadSetBrightness(f32::INFINITY)).is_err());
}

#[test]
fn key_changes_are_visible_before_the_next_beat_and_do_not_restart_the_guide() {
    let mut e = fixture(SECTIONS, 4, 0);
    e.sampler.send(SELECT_GUIDE).unwrap();
    e.sampler.playback(Start).unwrap();
    e.render(BAR + 128);
    assert_eq!(e.sampler.snapshot().key, Key::A);
    e.events();
    e.sampler.send(SetKey(Key::B)).unwrap();
    e.render(128);
    assert_eq!(e.sampler.snapshot().key, Key::B);
    assert_eq!(section(&e), (0, 1, false));
    assert!(e.events().is_empty());
}

#[test]
fn late_registration_refreshes_matches_and_keeps_original_number_slots() {
    let mut e = fixture(&[("intro", 2), ("Verse A! 23", 2)], 0, 0);
    e.sampler.send(SELECT_GUIDE).unwrap();
    e.sampler.playback(Start).unwrap();
    assert_eq!(impulses(&e.render(BAR), 1), numbers(1));
    e.add_cue("verse a 2", [1.5, 0.5]);
    e.add_cue("TWO!", [1.0, 1.0]);
    e.render(BAR);
    let counted = e.render(BAR);
    assert_eq!(counted[0][1], [0.75; 2]);
    assert_eq!(impulses(&counted, 1), numbers(12));
}

#[test]
fn muted_backing_start_still_runs_the_linked_guide_and_clock() {
    let mut e = fixture(SECTIONS, 4, 0);
    e.sampler
        .playback(PlaybackCommand::Launch(Launch {
            guide: Some(GUIDE),
            track: SONG_ID,
            key: Key::A,
            bpm: Bpm::new(120.0).unwrap(),
            meter: Meter::FourFour,
            audible: false,
            guide_count_in: false,
        }))
        .unwrap();
    assert_eq!(e.sampler.snapshot().transport, TransportState::Playing);
    assert_eq!(impulses(&e.render(BAR), 1), numbers(8));
    let first = e.render(BAR);
    assert!(impulses(&first, 2).is_empty());
    assert_eq!(impulses(&first, 0).len(), 8);
    assert_eq!(section(&e), (0, 1, false));
    e.sampler.playback(SetMuted(Bus::Track, false)).unwrap();
    assert_eq!(e.render(128)[0][2][0], 2.0 / 16.0);
}

#[test]
fn one_bar_sections_announce_the_following_section_immediately() {
    let mut e = fixture(&[("verse", 1), ("chorus", 1)], 0, 0);
    e.sampler.send(SELECT_GUIDE).unwrap();
    e.sampler.playback(Start).unwrap();
    assert_eq!(impulses(&e.render(BAR), 1), numbers(7));
    assert_eq!(impulses(&e.render(BAR), 1), numbers(9));
    assert_eq!(section(&e), (0, 1, false));
    assert!(impulses(&e.render(BAR), 1).is_empty());
    assert_eq!(section(&e), (1, 1, false));
    e.render(128);
    assert_eq!(e.sampler.snapshot().phase.unwrap(), TrackPhase::Tail);
}
