#![cfg(feature = "sampler")]

use samplerlib::sampler::{
    AudioBlock, AudioSource, Bpm, ClickMode, Cue, CueCountIn, CueCountInEvent, Guide, GuideSection,
    GuideSectionEvent, Key, Meter, Pad, PendingSwitch, Sampler, SamplerError, SamplerEvent, Track,
    TrackSampler, Uuid,
};

#[test]
fn sampler_events_preserve_their_ids_and_kinds() {
    let id = Uuid::from_u128(1);
    let custom = SamplerEvent::Custom { id };
    let section_change = SamplerEvent::SectionChanged { id };
    let beat = SamplerEvent::Beat;
    let bar = SamplerEvent::Bar;
    let track_start = SamplerEvent::TrackStarted { id };
    let track_end = SamplerEvent::TrackEnded { id };
    let guide_start = SamplerEvent::GuideStarted { id };
    let guide_end = SamplerEvent::GuideEnded { id };
    let pad_start = SamplerEvent::PadStarted { id };
    let pad_stop = SamplerEvent::PadStopped { id };
    let click_start = SamplerEvent::ClickStarted;
    let click_stop = SamplerEvent::ClickStopped;

    assert!(matches!(custom, SamplerEvent::Custom { id: event_id } if event_id == id));
    assert!(
        matches!(section_change, SamplerEvent::SectionChanged { id: event_id } if event_id == id)
    );
    assert_ne!(custom, section_change);
    assert_ne!(beat, bar);
    assert!(matches!(track_start, SamplerEvent::TrackStarted { id: event_id } if event_id == id));
    assert!(matches!(track_end, SamplerEvent::TrackEnded { id: event_id } if event_id == id));
    assert!(matches!(guide_start, SamplerEvent::GuideStarted { id: event_id } if event_id == id));
    assert!(matches!(guide_end, SamplerEvent::GuideEnded { id: event_id } if event_id == id));
    assert!(matches!(pad_start, SamplerEvent::PadStarted { id: event_id } if event_id == id));
    assert!(matches!(pad_stop, SamplerEvent::PadStopped { id: event_id } if event_id == id));
    assert_ne!(click_start, click_stop);
}

fn render_bar(sampler: &mut Sampler<'_>) {
    let [click, guide, track, pad] = &mut [[[0.0; 2]; 128]; 4];
    for _ in 0..96_000 / 128 {
        sampler.render(AudioBlock::new(click, guide, track, pad).unwrap());
    }
}

#[test]
fn track_attack_and_release_can_be_set_and_read() {
    let mut sampler = Sampler::new();

    sampler.track_set_attack_ms(125.0);
    sampler.track_set_release_ms(750.0);

    assert_eq!(sampler.track_attack_ms(), 125.0);
    assert_eq!(sampler.track_release_ms(), 750.0);
}

#[test]
fn registered_track_borrows_caller_storage() {
    let id = Uuid::from_u128(1);
    let samples = [[0.25, 0.5]];
    let mut sampler = Sampler::new();
    sampler
        .track_register(Track {
            id,
            samples: &samples,
            ..Track::default()
        })
        .unwrap();

    let registered_samples = sampler.track_get(id).unwrap().samples;
    sampler.track_unregister(id).unwrap();
    assert_eq!(registered_samples.as_ptr(), samples.as_ptr());
    assert!(sampler.track_list().is_empty());
}

#[test]
fn track_lookup_and_current_selection_are_independent() {
    let id = Uuid::from_u128(1);
    let missing = Uuid::from_u128(2);
    let mut sampler = Sampler::new();
    let track = Track {
        id,
        samples: &[[0.25, 0.5]],
        ..Track::default()
    };
    sampler.track_register(track).unwrap();

    assert!(sampler.track_get(missing).is_none());
    assert!(sampler.track_current().is_none());

    sampler.track_switch(Some(id)).unwrap();
    sampler.start().unwrap();
    assert_eq!(sampler.track_pending(), PendingSwitch::Start(id));
    assert!(sampler.track_current().is_none());
    assert_eq!(
        sampler.track_unregister(id),
        Err(SamplerError::AssetInUse(id))
    );
    render_bar(&mut sampler);
    assert_eq!(sampler.track_pending(), PendingSwitch::None);
    assert_eq!(sampler.track_current(), sampler.track_get(id));
    assert!(std::ptr::eq(
        sampler.track_current().unwrap().samples,
        sampler.track_get(id).unwrap().samples
    ));

    sampler.track_switch(None).unwrap();
    assert_eq!(sampler.track_pending(), PendingSwitch::Stop);
    assert!(sampler.track_current().is_some());
    render_bar(&mut sampler);
    assert!(sampler.track_current().is_none());
    assert!(sampler.track_get(id).is_some());
}

#[test]
fn rejected_track_commands_preserve_the_registered_track_and_selection() {
    let id = Uuid::from_u128(1);
    let missing = Uuid::from_u128(2);
    let original = Track {
        id,
        samples: &[[0.25, 0.5]],
        ..Track::default()
    };
    let mut sampler = Sampler::new();
    sampler.track_register(original.clone()).unwrap();
    sampler.track_switch(Some(id)).unwrap();
    sampler.start().unwrap();

    render_bar(&mut sampler);
    let duplicate = Track {
        bpm: Bpm::new(90.0).unwrap(),
        ..original.clone()
    };
    assert_eq!(
        sampler.track_register(duplicate),
        Err(SamplerError::DuplicateId(id))
    );
    assert_eq!(
        sampler.track_switch(Some(missing)),
        Err(SamplerError::NotFound(missing))
    );
    assert_eq!(
        sampler.track_unregister(missing),
        Err(SamplerError::NotFound(missing))
    );
    assert_eq!(sampler.track_list(), std::slice::from_ref(&original));
    assert_eq!(sampler.track_current(), Some(&original));

    assert_eq!(
        sampler.track_unregister(id),
        Err(SamplerError::AssetInUse(id))
    );
    sampler.track_switch(None).unwrap();
    render_bar(&mut sampler);
    sampler.track_unregister(id).unwrap();
    assert!(sampler.track_current().is_none());
}

#[test]
fn cue_track_and_pad_validation_requires_a_non_nil_id() {
    let samples = [[0.25, 0.5]];
    let id = Uuid::from_u128(1);
    let mut cue = Cue {
        samples: &samples,
        ..Cue::default()
    };
    let mut track = Track {
        samples: &samples,
        ..Track::default()
    };
    let mut pad = Pad {
        samples: &samples,
        ..Pad::default()
    };

    assert!(!cue.is_valid());
    assert!(!track.is_valid());
    assert!(!pad.is_valid());

    cue.id = id;
    track.id = id;
    pad.id = id;

    assert!(cue.is_valid());
    assert!(track.is_valid());
    assert!(pad.is_valid());
}

#[test]
fn duplicating_a_guide_section_gives_it_a_new_id() {
    let mut section = GuideSection::new(4);
    section.events.push(GuideSectionEvent::new(2));
    let duplicate = section.duplicate();
    let sections = [section, duplicate];
    let guide = Guide {
        id: Uuid::from_u128(1),
        track_id: None,
        sections: &sections,
    };

    assert!(guide.sections.iter().all(GuideSection::is_valid));
    assert_eq!(
        guide.sections[0].duration_beats,
        guide.sections[1].duration_beats
    );
    assert_ne!(guide.sections[0].id, guide.sections[1].id);
    assert_eq!(guide.sections[0].events[0].offset_beats, 2);
    assert_eq!(guide.sections[1].events[0].offset_beats, 2);
    assert_ne!(
        guide.sections[0].events[0].id,
        guide.sections[1].events[0].id
    );
}

#[test]
fn guide_can_link_a_registered_track_by_id() {
    let track_id = Uuid::from_u128(1);
    let mut sampler = Sampler::new();
    sampler
        .track_register(Track {
            id: track_id,
            samples: &[[0.25, 0.5]],
            ..Track::default()
        })
        .unwrap();

    assert_eq!(Guide::default().track_id, None);
    let guide = Guide {
        id: Uuid::from_u128(2),
        track_id: Some(track_id),
        ..Guide::default()
    };
    let linked_track = guide.track_id.and_then(|id| sampler.track_get(id));
    assert_eq!(linked_track.map(|track| track.id), Some(track_id));
}

#[test]
fn count_in_can_borrow_events_or_own_parsed_events() {
    let events = [
        CueCountInEvent::Number(1),
        CueCountInEvent::Silence,
        CueCountInEvent::Title,
    ];
    let borrowed = CueCountIn::new(&events);
    let parsed = String::from("1, . <title>")
        .parse::<CueCountIn<'_>>()
        .unwrap();

    assert_eq!(borrowed.events().as_ptr(), events.as_ptr());
    assert_eq!(borrowed, parsed);
    assert_eq!(parsed.to_string(), "1 . <title>");
    assert_eq!(CueCountIn::default().len(), 4);
}

#[test]
fn key_parsing_accepts_canonical_names_and_aliases() {
    for key in Key::ALL {
        assert_eq!(key.to_str().parse(), Ok(key));
    }
    assert_eq!(" C♯ ".parse(), Ok(Key::Cs));
    assert_eq!("d♭".parse(), Ok(Key::Db));
    assert_eq!("GS".parse(), Ok(Key::Gs));
    assert!("H".parse::<Key>().is_err());
}

#[test]
fn parsing_errors_use_sampler_error() {
    assert_eq!(
        "invalid".parse::<ClickMode>(),
        Err(SamplerError::InvalidClickMode)
    );
    assert_eq!("".parse::<CueCountIn>(), Err(SamplerError::EmptyCueCountIn));
    assert_eq!(
        "1 invalid".parse::<CueCountIn>(),
        Err(SamplerError::InvalidCueCountInToken {
            index: 1,
            token: "invalid".to_owned()
        })
    );
    assert_eq!("H".parse::<Key>(), Err(SamplerError::InvalidKey));
    assert_eq!("3/4".parse::<Meter>(), Err(SamplerError::InvalidMeter));
}

#[test]
fn listener_preserves_order_and_counts_overflow() {
    use samplerlib::sampler::{SamplerEvents, TimedSamplerEvent};
    use std::sync::mpsc::TryRecvError;

    let mut events = SamplerEvents::new(2.try_into().unwrap());
    events.emit(0, SamplerEvent::ClickStarted);
    let receiver = events.listen().unwrap();
    assert!(events.listen().is_none());
    assert_eq!(receiver.try_recv(), Err(TryRecvError::Empty));

    events.emit(100, SamplerEvent::Bar);
    events.emit(100, SamplerEvent::Beat);
    events.emit(101, SamplerEvent::ClickStopped);
    assert_eq!(receiver.dropped_events(), 1);
    assert_eq!(
        receiver.try_recv(),
        Ok(TimedSamplerEvent {
            frame: 100,
            event: SamplerEvent::Bar,
        })
    );
    events.emit(102, SamplerEvent::Beat);
    drop(events);
    for frame in [100, 102] {
        assert_eq!(
            receiver.try_recv(),
            Ok(TimedSamplerEvent {
                frame,
                event: SamplerEvent::Beat,
            })
        );
    }
    assert_eq!(receiver.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(receiver.dropped_events(), 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn listener_receives_on_another_thread_until_disconnect() {
    use samplerlib::sampler::SamplerEvents;

    let mut events = SamplerEvents::new(1.try_into().unwrap());
    let receiver = events.listen().unwrap();
    let listener = std::thread::spawn(move || {
        let received = receiver.recv().unwrap();
        assert_eq!(received.frame, 48000);
        assert_eq!(received.event, SamplerEvent::Beat);
        assert!(receiver.recv().is_err());
    });
    events.emit(48000, SamplerEvent::Beat);
    drop(events);
    listener.join().unwrap();
}

#[test]
fn timing_counts_musical_beats_in_both_meters() {
    use samplerlib::sampler::SAMPLE_RATE;
    for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(Bpm::new(invalid), Err(SamplerError::InvalidBpm));
    }
    for (meter, beats) in [(Meter::FourFour, 4), (Meter::SixEight, 2)] {
        let track = Track {
            meter,
            bpm: Bpm::new(120.0).unwrap(),
            offset_frames_till_first_beat: -100,
            offset_beats_till_first_bar: 1,
            ..Track::default()
        };
        let section = GuideSection::new(beats);
        let frames = 24_000 * i64::from(beats);
        assert_eq!(track.seconds_per_bar(), f64::from(beats) / 2.0);
        assert_eq!(track.frames_per_bar(SAMPLE_RATE), frames as f64);
        assert_eq!(track.bar_to_frame(1, SAMPLE_RATE), frames + 23900);
        assert_eq!(track.frame_to_bar(frames + 23900, SAMPLE_RATE), 1.0);
        assert_eq!(section.duration_bars(meter), 1.0);
        assert_eq!(
            section.duration_frames(track.bpm, SAMPLE_RATE),
            frames as u64
        );
        assert_eq!(CueCountIn::default().duration(track.bpm), 2.0);
    }
}

#[test]
fn guides_validate_links_ids_and_event_boundaries() {
    let mut section = GuideSection::new(-1);
    assert_eq!(
        section.validate(),
        Err(SamplerError::InvalidSection(section.id))
    );
    section.duration_beats = 4;
    let event = GuideSectionEvent::new(0);
    let id = event.id;
    section.events.push(event);
    assert!(section.is_valid());
    for offset in [-1, 4] {
        section.events[0].offset_beats = offset;
        assert_eq!(
            section.validate(),
            Err(SamplerError::InvalidEventOffset(id))
        );
    }
    section.events[0].offset_beats = 3;
    let sections = [section.clone(), section];
    let track_id = Uuid::from_u128(42);
    let mut guide = Guide {
        id: Uuid::from_u128(43),
        track_id: Some(track_id),
        sections: &sections[..1],
    };
    assert_eq!(guide.validate(&[]), Err(SamplerError::NotFound(track_id)));
    let tracks = [Track {
        id: track_id,
        samples: &[[0.0; 2]],
        ..Track::default()
    }];
    assert_eq!(guide.validate(&tracks), Ok(()));
    guide.sections = &sections;
    assert_eq!(
        guide.validate(&tracks),
        Err(SamplerError::DuplicateId(sections[0].id))
    );
}

#[test]
fn command_batches_are_bounded_and_report_backpressure() {
    use samplerlib::sampler::{SamplerCommand, SamplerCommands};
    let mut commands = SamplerCommands::new(2.try_into().unwrap());
    let mut controller = commands.controller().unwrap();
    assert!(commands.controller().is_none());
    let first = SamplerCommand::SetKey(Key::D);
    let second = SamplerCommand::SetMeter(Meter::SixEight);
    let third = SamplerCommand::TrackSwitch(None);
    let first_id = controller.try_send(first).unwrap();
    let second_id = controller.try_send(second).unwrap();
    assert_ne!(first_id, second_id);
    assert_eq!(
        controller.try_send(third),
        Err(SamplerError::CommandQueueFull)
    );
    let mut batch = commands.drain();
    let queued = batch.next().unwrap();
    assert_eq!((queued.id, queued.command), (first_id, first));
    let third_id = controller.try_send(third).unwrap();
    assert_eq!(
        batch
            .map(|entry| (entry.id, entry.command))
            .collect::<Vec<_>>(),
        [(second_id, second)]
    );
    assert_eq!(commands.pending_count(), 1);
    let queued = commands.try_recv().unwrap();
    assert_eq!((queued.id, queued.command), (third_id, third));
    assert_eq!(commands.try_recv(), None);
    drop(commands);
    assert_eq!(
        controller.try_send(first),
        Err(SamplerError::ControllerDisconnected)
    );
}

#[test]
fn observer_reads_the_latest_complete_snapshot() {
    use samplerlib::sampler::{SamplerSnapshot, SamplerSnapshots};
    let initial = SamplerSnapshot::default();
    let mut snapshots = SamplerSnapshots::new(initial);
    let mut observer = snapshots.observer().unwrap();
    assert!(snapshots.observer().is_none());
    assert_eq!(observer.snapshot(), initial);
    let mut state = initial;
    state.pending_key = Some(Key::D);
    snapshots.publish(state);
    state.position.frame = 48000;
    state.key = Key::D;
    state.pending_key = None;
    state.current_section = Some(Uuid::from_u128(123));
    snapshots.publish(state);
    drop(snapshots);
    assert_eq!(observer.snapshot(), state);
    assert_eq!(observer.snapshot(), state);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn snapshots_remain_consistent_across_threads() {
    use samplerlib::sampler::{SamplerSnapshot, SamplerSnapshots};
    let mut snapshots = SamplerSnapshots::new(SamplerSnapshot::default());
    let mut observer = snapshots.observer().unwrap();
    let writer = std::thread::spawn(move || {
        let mut state = SamplerSnapshot::default();
        for bar in 1..=10000 {
            state.position.bar = bar;
            state.position.frame = bar * 96000;
            snapshots.publish(state);
        }
    });
    while !writer.is_finished() {
        let position = observer.snapshot().position;
        assert_eq!(position.frame, position.bar * 96000);
    }
    writer.join().unwrap();
    assert_eq!(observer.snapshot().position.bar, 10000);
}

#[test]
fn transitions_validate_all_assets_and_linked_tracks() {
    use samplerlib::sampler::Transition;
    let track = Uuid::from_u128(1);
    let guide = Uuid::from_u128(2);
    let pad = Uuid::from_u128(3);
    let tracks = [Track {
        id: track,
        samples: &[[0.0; 2]],
        ..Track::default()
    }];
    let guides = [Guide {
        id: guide,
        track_id: Some(track),
        sections: &[GuideSection::new(4)],
    }];
    let mut change = Transition::default();
    assert_eq!(
        change.validate(&[], &[], &[]),
        Err(SamplerError::EmptyTransition)
    );
    change.key = Some(Key::D);
    change.guide = PendingSwitch::Start(guide);
    assert_eq!(
        change.validate(&[], &[], &[]),
        Err(SamplerError::NotFound(guide))
    );
    assert_eq!(
        change.validate(&[], &guides, &[]),
        Err(SamplerError::NotFound(track))
    );
    assert_eq!(change.validate(&tracks, &guides, &[]), Ok(()));
    change.track = PendingSwitch::Stop;
    assert_eq!(
        change.validate(&tracks, &guides, &[]),
        Err(SamplerError::ConflictingTrack(track))
    );
    change.track = PendingSwitch::Start(track);
    change.pad = PendingSwitch::Start(pad);
    assert_eq!(
        change.validate(&tracks, &guides, &[]),
        Err(SamplerError::NotFound(pad))
    );
}

#[test]
fn acknowledgements_distinguish_queued_scheduled_applied_and_rejected_commands() {
    use samplerlib::sampler::{
        CommandRejection, SamplerCommand, SamplerCommands, SamplerEvents, TimedSamplerEvent,
        Transition,
    };
    let mut commands = SamplerCommands::new(1.try_into().unwrap());
    let mut controller = commands.controller().unwrap();
    let mut events = SamplerEvents::new(3.try_into().unwrap());
    let receiver = events.listen().unwrap();
    let change = SamplerCommand::Transition(Transition {
        key: Some(Key::D),
        bpm: Some(Bpm::new(90.0).unwrap()),
        ..Transition::default()
    });
    let id = controller.try_send(change).unwrap();
    assert_eq!(
        controller.try_send(change),
        Err(SamplerError::CommandQueueFull)
    );
    let queued = commands.try_recv().unwrap();
    assert_eq!(queued.command, change);
    let pending = events.acknowledge(0, queued, Ok(()));
    assert_eq!(pending, Some(id));
    assert_eq!(
        receiver.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    );
    let click = controller
        .try_send(SamplerCommand::ClickSetActive(true))
        .unwrap();
    assert_eq!(
        events.acknowledge(128, commands.try_recv().unwrap(), Ok(())),
        None
    );
    let missing = Uuid::from_u128(5);
    let invalid = controller
        .try_send(SamplerCommand::TrackSwitch(Some(missing)))
        .unwrap();
    assert_eq!(
        events.acknowledge(
            256,
            commands.try_recv().unwrap(),
            Err(SamplerError::NotFound(missing))
        ),
        None
    );
    events.emit(
        96000,
        SamplerEvent::CommandApplied {
            id: pending.unwrap(),
        },
    );
    for (frame, event) in [
        (128, SamplerEvent::CommandApplied { id: click }),
        (
            256,
            SamplerEvent::CommandRejected {
                id: invalid,
                reason: CommandRejection::NotFound(missing),
            },
        ),
        (96000, SamplerEvent::CommandApplied { id }),
    ] {
        assert_eq!(receiver.try_recv(), Ok(TimedSamplerEvent { frame, event }));
    }
}

#[test]
fn shared_block_errors_convert_to_sampler_errors() {
    let mismatch = samplerlib::shared::AudioBlockLengthMismatch;
    let error = SamplerError::from(mismatch);
    assert_eq!(error, SamplerError::AudioBlockLengthMismatch);
    assert_eq!(error.to_string(), mismatch.to_string());
}

#[test]
fn linked_guide_transition_matrix() {
    use samplerlib::sampler::Transition;
    let [a, b, g] = [1, 2, 3].map(Uuid::from_u128);
    let tracks = [a, b].map(|id| Track {
        id,
        samples: &[[0.25; 2]],
        ..Track::default()
    });
    let sections = [GuideSection::new(4)];
    for track_id in [None, Some(a)] {
        let guides = [Guide {
            id: g,
            track_id,
            sections: &sections,
        }];
        for track in [
            PendingSwitch::None,
            PendingSwitch::Stop,
            PendingSwitch::Start(a),
            PendingSwitch::Start(b),
        ] {
            let change = Transition {
                guide: PendingSwitch::Start(g),
                track,
                ..Transition::default()
            };
            let expected = match (track_id, track) {
                (Some(_), PendingSwitch::Stop) => Err(SamplerError::ConflictingTrack(a)),
                (Some(_), PendingSwitch::Start(id)) if id == b => {
                    Err(SamplerError::ConflictingTrack(a))
                }
                _ => Ok(()),
            };
            assert_eq!(
                change.validate(&tracks, &guides, &[]),
                expected,
                "{change:?} linked to {track_id:?}"
            );
        }
    }
}

#[test]
fn wide_intervals_wrap_in_pad_metadata() {
    let pad = Pad {
        key: Key::C,
        ..Pad::default()
    };
    assert_eq!(pad.transpose_semitones(Key::B), -1);
}
