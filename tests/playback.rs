#![cfg(feature = "sampler")]

use samplerlib::sampler::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::Instant;

struct CountAllocations;

thread_local! {
    static HEAP_CALLS: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for CountAllocations {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HEAP_CALLS.with(|n| n.set(n.get() + 1));
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        HEAP_CALLS.with(|n| n.set(n.get() + 1));
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountAllocations = CountAllocations;

const TRACK: Uuid = Uuid::from_u128(1);
const GUIDE: Uuid = Uuid::from_u128(2);
const PAD: Uuid = Uuid::from_u128(3);

fn render(s: &mut Sampler<'_>, n: usize) -> [Vec<StereoFrame>; 4] {
    let mut buses = std::array::from_fn(|_| vec![[f32::NAN; 2]; n]);
    let [c, g, t, p] = &mut buses;
    s.render(AudioBlock::new(c, g, t, p).unwrap());
    buses
}

fn tone(n: usize) -> Vec<StereoFrame> {
    (0..n)
        .map(|i| {
            let v = (i as f32 * std::f32::consts::TAU / 48.0).sin() * 0.1;
            [v, -v]
        })
        .collect()
}

#[test]
fn callback_does_not_use_the_rust_heap() {
    let pcm = tone(192_000);
    let sections = [GuideSection::new(4)];
    let mut s = Sampler::new();
    s.click_register_hard(&[[1.0; 2]]);
    s.click_register_soft(&[[0.5; 2]]);
    s.register_named_cue(
        Cue {
            id: Uuid::from_u128(4),
            samples: &[[0.25; 2]; 129],
        },
        "one",
        0,
    )
    .unwrap();
    s.track_register(Track {
        id: TRACK,
        samples: &pcm,
        ..Default::default()
    })
    .unwrap();
    s.guide_register(Guide {
        id: GUIDE,
        track_id: Some(TRACK),
        sections: &sections,
    })
    .unwrap();
    s.pad_register(Pad {
        id: PAD,
        samples: &pcm[..480],
        loop_crossfade_frames: 48,
        ..Default::default()
    })
    .unwrap();
    let mut controller = s.controller().unwrap();
    let _events = s.listen().unwrap();
    let mut observer = s.observer().unwrap();
    controller
        .try_send(SamplerCommand::Transition(Transition {
            guide: PendingSwitch::Start(GUIDE),
            pad: PendingSwitch::Start(PAD),
            key: Some(Key::D),
            bpm: Some(Bpm::new(135.0).unwrap()),
            ..Default::default()
        }))
        .unwrap();
    controller
        .try_send(SamplerCommand::GuideSetLoop(true))
        .unwrap();
    controller
        .try_send(SamplerCommand::Playback(PlaybackCommand::Start))
        .unwrap();
    let mut buses = [[[0.0; 2]; 128]; 4];
    let mut slowest = std::time::Duration::ZERO;
    let begin = Instant::now();
    HEAP_CALLS.set(0);
    for _ in 0..2250 {
        let start = Instant::now();
        let [c, g, t, p] = &mut buses;
        s.render(AudioBlock::new(c, g, t, p).unwrap());
        std::hint::black_box(&buses);
        slowest = slowest.max(start.elapsed());
    }
    let calls = HEAP_CALLS.get();
    let elapsed = begin.elapsed();
    assert_eq!(calls, 0);
    assert_eq!(observer.snapshot().position.frame, 288_000);
    assert!(buses[2].iter().any(|v| v[0].abs() > 0.01));
    assert!(buses[3].iter().any(|v| v[0].abs() > 0.01));
    eprintln!("6 s of stereo backing, pad, guide and click rendered in {elapsed:?}, slowest 128-frame block took {slowest:?}");
}

#[test]
fn selection_borrows_pcm_and_preserves_playback_across_pause_and_stop() {
    let pcm = vec![[0.125, -0.25]; 100_000];
    let mut s = Sampler::new();
    s.track_register(Track {
        id: TRACK,
        samples: &pcm,
        offset_frames_till_first_beat: 23999,
        offset_beats_till_first_bar: -1,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(s.track_list()[0].samples.as_ptr(), pcm.as_ptr());
    s.playback(PlaybackCommand::SetGuideEnabled(false)).unwrap();
    s.track_switch(Some(TRACK)).unwrap();
    assert_eq!(
        s.track_unregister(TRACK),
        Err(SamplerError::AssetInUse(TRACK))
    );
    assert!(render(&mut s, 5).iter().flatten().all(|v| *v == [0.0; 2]));
    s.start().unwrap();
    assert_eq!(render(&mut s, 2)[2], [[0.0; 2], pcm[0]]);
    s.pause().unwrap();
    assert!(render(&mut s, 91).iter().flatten().all(|v| *v == [0.0; 2]));
    assert_eq!(s.position().frame, 2);
    s.start().unwrap();
    s.stop().unwrap();
    let block = render(&mut s, 96_020);
    assert_eq!(block[2][95_997], pcm[0]);
    assert!(block
        .iter()
        .all(|b| b[95_998..].iter().all(|v| *v == [0.0; 2])));
    assert_eq!(s.snapshot().transport, TransportState::Stopped);
    assert_eq!(s.start(), Err(SamplerError::Stopped));
}

#[test]
fn queue_supersedes_whole_transitions_and_acknowledges_at_the_applied_frame() {
    let mut s = Sampler::with_timing(Timing::Musical);
    let mut controller = s.controller().unwrap();
    let events = s.listen().unwrap();
    let mut observer = s.observer().unwrap();
    assert!(s.controller().is_none() && s.listen().is_none() && s.observer().is_none());
    s.set_meter(Meter::SixEight);
    s.click_register_hard(&[[1.0; 2]]);
    s.click_register_soft(&[[0.25; 2]]);
    s.start().unwrap();
    let first = render(&mut s, 8001);
    assert_eq!(first[0][8000], [0.25; 2]);
    let old = controller
        .try_send(SamplerCommand::Transition(Transition {
            key: Some(Key::B),
            bpm: Some(Bpm::new(60.0).unwrap()),
            ..Default::default()
        }))
        .unwrap();
    let id = controller
        .try_send(SamplerCommand::SetBpm(Bpm::new(100.0).unwrap()))
        .unwrap();
    let bad = controller
        .try_send(SamplerCommand::TrackSwitch(Some(TRACK)))
        .unwrap();
    render(&mut s, 15999);
    assert_eq!(observer.snapshot().pending_key, None);
    assert_eq!(s.position().beat, 1);
    assert_eq!(s.bpm().value(), 120.0);
    assert_eq!(render(&mut s, 1)[0][0], [1.0; 2]);
    assert_eq!(observer.snapshot().bpm.value(), 100.0);
    let results: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
        .filter(|e| {
            matches!(
                e.event,
                SamplerEvent::CommandRejected { .. } | SamplerEvent::CommandApplied { .. }
            )
        })
        .collect();
    assert_eq!(
        results,
        [
            TimedSamplerEvent {
                frame: 8001,
                event: SamplerEvent::CommandRejected {
                    id: old,
                    reason: CommandRejection::Superseded
                }
            },
            TimedSamplerEvent {
                frame: 8001,
                event: SamplerEvent::CommandRejected {
                    id: bad,
                    reason: CommandRejection::NotFound(TRACK)
                }
            },
            TimedSamplerEvent {
                frame: 24000,
                event: SamplerEvent::CommandApplied { id }
            },
        ]
    );
}

#[test]
fn jump_counts_into_the_destination_over_the_last_bar_of_the_linked_track() {
    const BAR: usize = 96_000;
    let sections = [
        GuideSection::new(32),
        GuideSection::new(4),
        GuideSection::new(8),
    ];
    let mut pcm = vec![[0.25, 0.0]; 11 * BAR];
    pcm[8 * BAR..9 * BAR].fill([0.0, 0.5]);
    pcm[9 * BAR - 1] = [0.0, 0.875];
    pcm[9 * BAR..].fill([0.75; 2]);
    for timing in [Timing::Sampler, Timing::Musical] {
        let mut s = Sampler::with_timing(timing);
        let events = s.listen().unwrap();
        s.track_register(Track {
            id: TRACK,
            samples: &pcm,
            ..Default::default()
        })
        .unwrap();
        s.guide_register(Guide {
            id: GUIDE,
            track_id: Some(TRACK),
            sections: &sections,
        })
        .unwrap();
        s.cue_register(Cue {
            id: sections[1].id,
            samples: &[[0.5; 2]],
        })
        .unwrap();
        s.register_named_cue(
            Cue {
                id: sections[2].id,
                samples: &[[0.75; 2]; 4],
            },
            "C",
            2,
        )
        .unwrap();
        s.register_named_cue(
            Cue {
                id: Uuid::from_u128(4),
                samples: &[[1.0; 2]],
            },
            "four",
            0,
        )
        .unwrap();
        s.guide_switch(Some(GUIDE)).unwrap();
        s.start().unwrap();
        render(&mut s, 4 * BAR + 1);
        assert_eq!(s.snapshot().section.unwrap().bar, 4);
        s.guide_jump_section(sections[2].id).unwrap();
        let before = render(&mut s, 4 * BAR - 1);
        assert!(before[2].iter().all(|f| *f == [0.25, 0.0]));
        assert!(before[1][..4 * BAR - 4].iter().all(|f| *f == [0.0; 2]));
        assert_eq!(before[1][4 * BAR - 4..], [[0.75; 2]; 3]);
        let last = render(&mut s, BAR);
        assert_eq!(s.snapshot().section.unwrap().bar, 8);
        assert_eq!(s.guide_current_section(), Some(sections[0].id));
        assert_eq!(s.guide_pending_section(), Some(sections[2].id));
        assert_eq!(last[2][0], [0.25, 0.0]);
        for (i, &[left, right]) in last[2][..BAR - 1].iter().enumerate() {
            let angle = i as f32 / (BAR - 1) as f32 * std::f32::consts::FRAC_PI_2;
            assert!((left - 0.25 * angle.cos()).abs() < 1e-6);
            assert!((right - 0.5 * angle.sin()).abs() < 1e-6);
        }
        assert_eq!(last[2][BAR - 1], [0.0, 0.875]);
        assert_eq!(last[1][0], [0.75; 2]);
        assert_eq!(last[1][3 * BAR / 4], [1.0; 2]);
        let landed = render(&mut s, BAR);
        assert_eq!(s.guide_current_section(), Some(sections[2].id));
        assert_eq!(s.guide_pending_section(), None);
        assert!(landed[2].iter().all(|f| *f == [0.75; 2]));
        assert!(landed[1].iter().all(|f| *f == [0.0; 2]));
        assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|e| {
            e.frame == (9 * BAR) as u64 && e.event == SamplerEvent::SectionJumped { index: 2 }
        }));
    }
}

#[test]
fn backward_jump_fades_only_over_available_pickup_frames() {
    const BAR: usize = 96_000;
    let sections = [GuideSection::new(4), GuideSection::new(8)];
    let mut pcm = vec![[0.25, 0.0]; 4 * BAR];
    pcm[..1001].fill([0.0, 0.5]);
    pcm[1001] = [0.75; 2];
    let mut s = Sampler::new();
    s.track_register(Track {
        id: TRACK,
        samples: &pcm,
        offset_frames_till_first_beat: 1001,
        ..Default::default()
    })
    .unwrap();
    s.guide_register(Guide {
        id: GUIDE,
        track_id: Some(TRACK),
        sections: &sections,
    })
    .unwrap();
    s.guide_switch(Some(GUIDE)).unwrap();
    s.start().unwrap();
    render(&mut s, 2 * BAR + 1);
    s.guide_jump_section(sections[0].id).unwrap();
    let before = render(&mut s, 2 * BAR - 1002);
    assert!(before[2].iter().all(|f| *f == [0.25, 0.0]));
    let start = render(&mut s, 501);
    assert_eq!(start[2][0], [0.25, 0.0]);
    let gain = std::f32::consts::FRAC_1_SQRT_2;
    assert!((start[2][500][0] - 0.25 * gain).abs() < 1e-6);
    assert!((start[2][500][1] - 0.5 * gain).abs() < 1e-6);
    let end = render(&mut s, 501);
    assert_eq!(end[2][499], [0.0, 0.5]);
    assert_eq!(end[2][500], pcm[1001]);
}

#[test]
fn jump_pickup_uses_the_custom_count_length_and_live_pitch_and_tempo() {
    const BAR: usize = 72_000;
    let sections = [
        GuideSection::new(8),
        GuideSection::new(4),
        GuideSection::new(4),
    ];
    let mut pcm = tone(4 * 96_000);
    pcm[..2 * 96_000].fill([0.0; 2]);
    let mut s = Sampler::new();
    s.track_register(Track {
        id: TRACK,
        samples: &pcm,
        ..Default::default()
    })
    .unwrap();
    s.guide_register(Guide {
        id: GUIDE,
        track_id: Some(TRACK),
        sections: &sections,
    })
    .unwrap();
    s.cue_set_count_in("<title> 2".parse().unwrap());
    s.set_bpm(Bpm::new(160.0).unwrap());
    s.set_key(Key::E);
    s.guide_switch(Some(GUIDE)).unwrap();
    s.start().unwrap();
    render(&mut s, BAR + 1);
    s.guide_jump_section(sections[2].id).unwrap();
    let before = render(&mut s, BAR + BAR / 2 - 1);
    assert!(before[2].iter().all(|f| *f == [0.0; 2]));
    let mut buses = std::array::from_fn(|_| vec![[0.0; 2]; BAR]);
    let [c, g, t, p] = &mut buses;
    HEAP_CALLS.set(0);
    s.render(AudioBlock::new(c, g, t, p).unwrap());
    assert_eq!(HEAP_CALLS.get(), 0);
    for window in [&t[12_000..36_000], &t[36_000..60_000]] {
        let crossings = window
            .windows(2)
            .filter(|w| w[0][0] <= 0.0 && w[1][0] > 0.0)
            .count();
        assert!((620..640).contains(&crossings), "{crossings}");
        assert!(window.iter().any(|f| f[0].abs() > 0.05));
    }
    assert_eq!(s.guide_current_section(), Some(sections[2].id));
}

#[test]
fn custom_jump_counts_end_on_the_section_boundary_between_bars() {
    const BEAT: usize = 24_000;
    let sections = [GuideSection::new(9), GuideSection::new(8)];
    for pattern in ["<title> 2", "<title> . . . . 2"] {
        let mut s = Sampler::new();
        s.guide_register(Guide {
            id: GUIDE,
            track_id: None,
            sections: &sections,
        })
        .unwrap();
        s.register_named_cue(
            Cue {
                id: sections[1].id,
                samples: &[[0.5; 2]; 3],
            },
            "destination",
            1,
        )
        .unwrap();
        s.register_named_cue(
            Cue {
                id: Uuid::from_u128(4),
                samples: &[[1.0; 2]],
            },
            "two",
            0,
        )
        .unwrap();
        s.cue_set_count_in(pattern.parse().unwrap());
        s.guide_switch(Some(GUIDE)).unwrap();
        s.start().unwrap();
        render(&mut s, 5 * BEAT);
        s.guide_jump_section(sections[1].id).unwrap();
        let block = render(&mut s, 9 * BEAT);
        let mut expected = vec![[0.0; 2]; 9 * BEAT];
        let start = (8 - s.cue_count_in().len()) * BEAT;
        expected[start - 2..=start].fill([0.5; 2]);
        expected[7 * BEAT] = [1.0; 2];
        assert!(block[1] == expected);
        assert_eq!(s.guide_current_section(), Some(sections[1].id));
    }
}

#[test]
fn musical_jump_waits_for_section_end_and_emits_intra_block_events() {
    let mut sections = [
        GuideSection::new(5),
        GuideSection::new(4),
        GuideSection::new(2),
    ];
    let event = GuideSectionEvent::new(3);
    let custom = event.id;
    sections[0].events.push(event);
    let mut s = Sampler::with_timing(Timing::Musical);
    let events = s.listen().unwrap();
    s.guide_register(Guide {
        id: GUIDE,
        track_id: None,
        sections: &sections,
    })
    .unwrap();
    s.guide_switch(Some(GUIDE)).unwrap();
    s.start().unwrap();
    render(&mut s, 96_001);
    s.guide_jump_section(sections[1].id).unwrap();
    s.guide_jump_section(sections[2].id).unwrap();
    render(&mut s, 119_999);
    assert_eq!(s.guide_current_section(), Some(sections[0].id));
    render(&mut s, 42);
    assert_eq!(s.guide_current_section(), Some(sections[2].id));
    assert!(std::iter::from_fn(|| events.try_recv().ok())
        .any(|e| e.frame == 168_000 && e.event == SamplerEvent::Custom { id: custom }));
}

#[test]
fn validates_levels_envelopes_click_modes_and_source_bounds() {
    let mut s = Sampler::new();
    s.click_register_hard(&[[1.0; 2]]);
    for command in [
        SamplerCommand::SetBpm(Bpm::new(401.0).unwrap()),
        SamplerCommand::ClickSetMode(ClickMode::Soft),
        SamplerCommand::PadSetActive(true),
        SamplerCommand::PadSetBrightness(f32::NAN),
        SamplerCommand::PadSetAttackMs(-1.0),
        SamplerCommand::PadSetReleaseMs(f32::INFINITY),
        SamplerCommand::TrackSetGainDb(f32::NAN),
    ] {
        assert!(s.send(command).is_err());
    }
    assert_eq!(
        s.track_register(Track {
            id: TRACK,
            samples: &[[0.0; 2]],
            offset_frames_till_first_beat: i64::MAX,
            offset_beats_till_first_bar: 1,
            ..Default::default()
        }),
        Err(SamplerError::InvalidAsset(TRACK))
    );
    assert!(s
        .pad_set_eq(TonicPadEqConfig {
            initial_brightness: 1.1,
            ..Default::default()
        })
        .is_err());
}

#[test]
fn stretch_preserves_tempo_and_pitch_independently() {
    let pcm = tone(96_000);
    let mut s = Sampler::new();
    s.track_register(Track {
        id: TRACK,
        samples: &pcm,
        ..Default::default()
    })
    .unwrap();
    s.playback(PlaybackCommand::SetGuideEnabled(false)).unwrap();
    s.track_switch(Some(TRACK)).unwrap();
    s.set_bpm(Bpm::new(160.0).unwrap());
    s.set_key(Key::E);
    s.start().unwrap();
    let audio = render(&mut s, 72_512);
    let crossings = audio[2][12000..60000]
        .windows(2)
        .filter(|w| w[0][0] <= 0.0 && w[1][0] > 0.0)
        .count();
    assert!((1245..1275).contains(&crossings), "{crossings}");
    assert!(audio[2][72_002..].iter().all(|f| *f == [0.0; 2]));
    assert_eq!(s.snapshot().phase, Some(TrackPhase::Finished));
}

#[test]
fn long_anchored_cue_and_missing_numbers_are_independent_of_block_size() {
    let title = Uuid::from_u128(4);
    let voice = vec![[1.5, 0.5]; 14004];
    let mut s = Sampler::new();
    s.register_named_cue(
        Cue {
            id: title,
            samples: &voice,
        },
        "title",
        14000,
    )
    .unwrap();
    s.register_named_cue(
        Cue {
            id: Uuid::from_u128(5),
            samples: &[[1.0; 2]],
        },
        "TWO!",
        0,
    )
    .unwrap();
    s.playback(PlaybackCommand::CountIn(Some(title))).unwrap();
    assert_eq!(
        s.cue_unregister(title),
        Err(SamplerError::AssetInUse(title))
    );
    s.start().unwrap();
    let data = render(&mut s, 120_002);
    assert_eq!(data[1][81998], [0.0; 2]);
    assert!(data[1][81999..96003].iter().all(|x| *x == [0.75; 2]));
    assert_eq!(data[1][96003], [0.0; 2]);
    assert_eq!(data[1][120000], [1.0; 2]);
}

#[test]
fn replaced_guide_releases_its_implicit_track_and_keeps_standalone_backing() {
    let sections = [GuideSection::new(4)];
    let other = Uuid::from_u128(5);
    let pcm = vec![[0.25; 2]; 300_000];
    let mut s = Sampler::new();
    s.track_register(Track {
        id: TRACK,
        samples: &pcm,
        ..Default::default()
    })
    .unwrap();
    s.guide_register(Guide {
        id: GUIDE,
        track_id: Some(TRACK),
        sections: &sections,
    })
    .unwrap();
    s.guide_register(Guide {
        id: other,
        track_id: None,
        sections: &sections,
    })
    .unwrap();
    s.guide_switch(Some(GUIDE)).unwrap();
    assert_eq!(s.track_pending(), PendingSwitch::Start(TRACK));
    s.guide_switch(Some(other)).unwrap();
    assert_eq!(s.track_pending(), PendingSwitch::None);
    s.track_switch(Some(TRACK)).unwrap();
    s.start().unwrap();
    render(&mut s, 96_001);
    s.guide_switch(None).unwrap();
    let block = render(&mut s, 96_000);
    assert!(s.guide_current().is_none());
    assert_eq!(block[2][95_999], [0.25; 2]);
    assert!(s.track_current().is_some());
}

#[test]
fn gain_retargets_overlapping_clicks_and_mute_keeps_time() {
    let click = vec![[0.25; 2]; 12005];
    let mut s = Sampler::new();
    s.click_register_hard(&click);
    s.click_set_mode(ClickMode::Hard);
    s.start().unwrap();
    render(&mut s, 11999);
    s.playback(PlaybackCommand::SetVolume(Bus::Click, 0.5))
        .unwrap();
    assert_eq!(render(&mut s, 2)[0], [[0.125; 2], [0.25; 2]]);
    s.playback(PlaybackCommand::SetMuted(Bus::Click, true))
        .unwrap();
    assert_eq!(render(&mut s, 10)[0], [[0.0; 2]; 10]);
    s.playback(PlaybackCommand::SetMuted(Bus::Click, false))
        .unwrap();
    assert_eq!(render(&mut s, 1)[0], [[0.125; 2]]);
    s.playback(PlaybackCommand::SetVolume(Bus::Click, 0.0))
        .unwrap();
    assert_eq!(render(&mut s, 1)[0], [[0.0; 2]]);
}

#[test]
fn track_envelope_begins_at_audio_and_releases_at_the_stop_boundary() {
    let pcm = vec![[0.25; 2]; 100_000];
    let mut s = Sampler::new();
    s.track_register(Track {
        id: TRACK,
        samples: &pcm,
        ..Default::default()
    })
    .unwrap();
    s.track_set_attack_ms(10.0);
    s.track_set_release_ms(10.0);
    s.track_switch(Some(TRACK)).unwrap();
    s.start().unwrap();
    let opening = render(&mut s, 96_481);
    assert_eq!(opening[2][96_000], [0.0; 2]);
    assert_eq!(opening[2][96_240], [0.125; 2]);
    assert_eq!(opening[2][96_480], [0.25; 2]);
    s.track_switch(None).unwrap();
    render(&mut s, 96_000 - 481);
    let release = render(&mut s, 481);
    assert_eq!(release[2][0], [0.25; 2]);
    assert_eq!(release[2][240], [0.125; 2]);
    assert_eq!(release[2][480], [0.0; 2]);
    assert!(s.track_current().is_none());
    s.track_unregister(TRACK).unwrap();
}

#[test]
fn pad_mute_advances_and_releasing_voices_keep_assets_in_use() {
    let pcm = tone(480);
    let mut s = Sampler::new();
    s.pad_register(Pad {
        id: PAD,
        samples: &pcm,
        ..Default::default()
    })
    .unwrap();
    s.pad_set_attack_ms(0.0);
    s.pad_set_release_ms(0.0);
    s.pad_set_active(true);
    s.playback(PlaybackCommand::SetMuted(Bus::Pad, true))
        .unwrap();
    assert!(render(&mut s, 2400)[3].iter().all(|v| *v == [0.0; 2]));
    s.playback(PlaybackCommand::SetMuted(Bus::Pad, false))
        .unwrap();
    assert!(render(&mut s, 48)[3].iter().any(|v| v[0].abs() > 0.02));
    s.pad_set_active(false);
    assert_eq!(s.pad_unregister(PAD), Err(SamplerError::AssetInUse(PAD)));
    render(&mut s, 240);
    s.pad_unregister(PAD).unwrap();
    assert!(s.snapshot().pad_active);
    render(&mut s, 48_000);
    assert!(!s.snapshot().pad_active);
}

#[test]
fn jumping_back_after_silence_does_not_replay_stale_audio() {
    let sections = [GuideSection::new(12)];
    let mut s = Sampler::new();
    s.track_register(Track {
        id: TRACK,
        samples: &[[0.25, -0.25]; 512],
        ..Default::default()
    })
    .unwrap();
    s.guide_register(Guide {
        id: GUIDE,
        track_id: Some(TRACK),
        sections: &sections,
    })
    .unwrap();
    s.guide_switch(Some(GUIDE)).unwrap();
    s.start().unwrap();
    render(&mut s, 384_000);
    s.guide_jump_section(sections[0].id).unwrap();
    let restart = render(&mut s, 240);
    assert_eq!(restart[2][0], [0.0; 2]);
    assert_eq!(restart[2][239], [0.25, -0.25]);
}
