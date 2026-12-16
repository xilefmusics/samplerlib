use super::*;
use crate::sample::Sample;
use crate::sampler::{
    BufferedStereoWriter, ClickMode, CueBank, CueConfig, NextBarChange, PlaybackError, Sampler,
    SamplerEvent, SamplerMessage, SamplerMessageQueue, SectionJump, StereoBuffer, TonicPadMessage,
    TrackSelection, BUFFER_FRAMES,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct TestTrackConfig {
    pub config: TrackConfig,
    pub path: PathBuf,
}

pub struct TestWavs(PathBuf);

impl TestWavs {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "samplerlib-tracks-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create test WAV directory: {error}"),
            }
        }
    }

    pub fn track(
        &self,
        id: &str,
        rate: u32,
        channels: u16,
        pcm: &[i16],
        offset_frames_till_first_beat: i64,
    ) -> TestTrackConfig {
        let path = self.0.join(format!("{id}.wav"));
        let data_len = (pcm.len() * 2) as u32;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((36 + data_len).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(channels.to_le_bytes());
        bytes.extend(rate.to_le_bytes());
        bytes.extend((rate * u32::from(channels) * 2).to_le_bytes());
        bytes.extend((channels * 2).to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data_len.to_le_bytes());
        bytes.extend(pcm.iter().flat_map(|sample| sample.to_le_bytes()));
        fs::write(&path, bytes).unwrap();
        TestTrackConfig {
            config: TrackConfig {
                id: id.into(),
                bpm: 300.0,
                key: MusicalKey::A,
                offset_frames_till_first_beat,
                offset_beats_till_first_bar: 0,
                sections: Vec::new(),
            },
            path,
        }
    }
}

impl Drop for TestWavs {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Writer(u32);

type Callback = Box<dyn FnMut(&mut StereoBuffer) + Send>;

impl BufferedStereoWriter for Writer {
    type Playback = Callback;

    fn sample_rate(&self) -> u32 {
        self.0
    }

    fn start(
        self,
        render: impl FnMut(&mut StereoBuffer) + Send + 'static,
    ) -> Result<Self::Playback, PlaybackError> {
        Ok(Box::new(render))
    }
}

fn click_samples() -> (Sample, Sample) {
    let one_frame = |value| Sample::from_samples(vec![value; 2]).unwrap();
    (one_frame(0.5), one_frame(0.0))
}

fn record(callback: &mut Callback, blocks: usize) -> Vec<[f32; 2]> {
    let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
    let mut result = Vec::new();
    for _ in 0..blocks {
        callback(&mut buffer);
        result.extend(buffer);
    }
    result
}

fn with_render_pump<T>(
    sampler: &mut crate::sampler::TestSampler<Callback>,
    operation: impl FnOnce(&Sampler) -> T,
) -> T {
    let callback = sampler
        .audio
        .writers
        .remove(0)
        .downcast::<Callback>()
        .unwrap();
    let stopped = Arc::new(AtomicBool::new(false));
    let thread_stopped = Arc::clone(&stopped);
    let renderer = std::thread::spawn(move || {
        let mut callback = *callback;
        let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
        while !thread_stopped.load(Ordering::Acquire) {
            callback(&mut buffer);
            std::thread::yield_now();
        }
    });
    let result = operation(&sampler.sampler);
    stopped.store(true, Ordering::Release);
    renderer.join().unwrap();
    result
}

#[test]
fn playback_status_follows_count_in_section_bars_loop_and_pause() {
    let wavs = TestWavs::new();
    let mut config = wavs.track("status", 1280, 1, &[100; 8192], 0);
    config.config.sections = [("Intro", 2), ("Chorus", 1)]
        .into_iter()
        .map(|(name, bars)| TrackSection {
            name: name.into(),
            bars,
        })
        .collect();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("status").unwrap();
    let mut sampler = Sampler::builder()
        .with_audio_writer(Writer(1280))
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .with_track_bank(bank)
        .with_bpm(300.0)
        .build()
        .unwrap();
    let events = sampler.listen().unwrap();
    let sender = sampler.sender();
    sender.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    assert_eq!(
        sampler.playback_status().pending_track,
        Some(TrackSelection::Select(track))
    );
    assert!(sampler.playback_status().track.is_none());
    sender.send(SamplerMessage::Start).unwrap();
    record(&mut sampler.audio[0], 1);
    assert_eq!(events.try_recv(), Ok(SamplerEvent::Playing));
    assert_eq!(
        sampler.playback_status().track.unwrap().phase,
        TrackPhase::CountIn
    );
    assert!(sampler.playback_status().pending_track.is_none());

    record(&mut sampler.audio[0], 8);
    let first = sampler.playback_status().track.unwrap().section.unwrap();
    assert_eq!((first.index, first.bar, first.looping), (0, 1, false));
    assert_eq!(
        events.try_recv(),
        Ok(SamplerEvent::SectionChanged {
            section: Some((track, 0))
        })
    );
    record(&mut sampler.audio[0], 8);
    assert_eq!(
        sampler
            .playback_status()
            .track
            .unwrap()
            .section
            .unwrap()
            .bar,
        2
    );

    sender.send(SamplerMessage::SetSectionLoop(true)).unwrap();
    record(&mut sampler.audio[0], 8);
    let looped = sampler.playback_status().track.unwrap().section.unwrap();
    assert_eq!((looped.index, looped.bar, looped.looping), (1, 1, true));
    assert_eq!(
        events.try_recv(),
        Ok(SamplerEvent::SectionChanged {
            section: Some((track, 1))
        })
    );

    sender.send(SamplerMessage::Pause).unwrap();
    sender.send(SamplerMessage::SetGuideVolume(0.25)).unwrap();
    sender.send(SamplerMessage::StopGuide).unwrap();
    record(&mut sampler.audio[0], 16);
    let paused = sampler.playback_status();
    assert_eq!(paused.transport, crate::sampler::TransportState::Paused);
    assert_eq!(paused.track.unwrap().section, Some(looped));
    assert_eq!(events.try_recv(), Ok(SamplerEvent::Paused));
    let mixer = paused.mixer.unwrap();
    assert_eq!(mixer.guide_volume, 0.25);
    assert!(!mixer.guide_enabled);

    sender.send(SamplerMessage::Start).unwrap();
    sender.send(SamplerMessage::SetSectionLoop(false)).unwrap();
    sender.send(SamplerMessage::JumpToSection(0)).unwrap();
    record(&mut sampler.audio[0], 8);
    let jumped = sampler.playback_status().track.unwrap().section.unwrap();
    assert_eq!((jumped.index, jumped.bar, jumped.looping), (0, 1, false));
    assert_eq!(events.try_recv(), Ok(SamplerEvent::Playing));
    assert_eq!(
        events.try_recv(),
        Ok(SamplerEvent::SectionJumped { index: 0 })
    );
    assert_eq!(
        events.try_recv(),
        Ok(SamplerEvent::SectionChanged {
            section: Some((track, 0))
        })
    );
    sender.send(SamplerMessage::SetTrack(None)).unwrap();
    record(&mut sampler.audio[0], 8);
    assert_eq!(
        events.try_recv(),
        Ok(SamplerEvent::SectionChanged { section: None })
    );
}

#[test]
fn section_jump_waits_for_section_end_and_latest_request_wins() {
    let wavs = TestWavs::new();
    let mut config = wavs.track("song", 1280, 1, &[100; 8192], 0);
    config.config.sections = [("Intro", 2), ("Verse", 1), ("Chorus", 1)]
        .into_iter()
        .map(|(name, bars)| TrackSection {
            name: name.into(),
            bars,
        })
        .collect();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("song").unwrap();
    let mut sampler = Sampler::builder()
        .with_audio_writer(Writer(1280))
        .with_track_bank(bank)
        .with_bpm(300.0)
        .build()
        .unwrap();
    let events = sampler.listen().unwrap();
    let sender = sampler.sender();
    sender.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    sender.send(SamplerMessage::Start).unwrap();
    record(&mut sampler.audio[0], 1);
    record(&mut sampler.audio[0], 8);
    assert_eq!(
        sampler
            .playback_status()
            .track
            .unwrap()
            .section
            .unwrap()
            .index,
        0
    );
    events.try_iter().for_each(drop);

    sender.send(SamplerMessage::JumpToSection(2)).unwrap();
    record(&mut sampler.audio[0], 8);
    let current = sampler.playback_status().track.unwrap().section.unwrap();
    assert_eq!((current.index, current.bar), (0, 2));
    assert!(!events
        .try_iter()
        .any(|event| matches!(event, SamplerEvent::SectionJumped { .. })));

    sender.send(SamplerMessage::JumpToSection(1)).unwrap();
    record(&mut sampler.audio[0], 8);
    let jumped = sampler.playback_status().track.unwrap().section.unwrap();
    assert_eq!((jumped.index, jumped.bar), (1, 1));
    assert!(events
        .try_iter()
        .any(|event| event == SamplerEvent::SectionJumped { index: 1 }));
}

#[test]
fn deferred_section_jump_does_not_repeat_the_destination_count_in() {
    let wavs = TestWavs::new();
    let mut config = wavs.track("song", 1280, 1, &[0; 8192], 0);
    config.config.sections = [("Intro", 2), ("Verse", 1)]
        .into_iter()
        .map(|(name, bars)| TrackSection {
            name: name.into(),
            bars,
        })
        .collect();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("song").unwrap();
    let cue = wavs.track("verse", 1280, 1, &[8192], 0);
    let cues = CueBank::load([CueConfig {
        id: cue.config.id,
        path: cue.path,
    }])
    .unwrap();
    let mut sampler = Sampler::builder()
        .with_audio_writer(Writer(1280))
        .with_track_bank(bank)
        .with_cue_bank(cues)
        .with_click_samples(click_samples())
        .with_bpm(300.0)
        .build()
        .unwrap();
    let sender = sampler.sender();
    sender.send(SamplerMessage::SetClickVolume(0.0)).unwrap();
    sender.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    sender.send(SamplerMessage::Start).unwrap();
    let callback = &mut sampler.audio[0];
    let mut frames = record(callback, 1);
    frames.extend(record(callback, 8));
    sender.send(SamplerMessage::JumpToSection(1)).unwrap();
    frames.extend(record(callback, 16));

    let count_in_frames: Vec<_> = frames
        .iter()
        .enumerate()
        .filter_map(|(index, frame)| (frame[0] == 0.25).then_some(index))
        .collect();
    assert_eq!(count_in_frames, [2048]);
}

#[test]
fn track_toggle_waits_for_a_bar_and_restarts_the_last_selection() {
    let wavs = TestWavs::new();
    let bank = TrackBank::from_test_files([
        wavs.track("first", 1280, 1, &[100; 8192], 0),
        wavs.track("second", 1280, 1, &[200; 8192], 0),
    ])
    .unwrap();
    let first = bank.id("first").unwrap();
    let second = bank.id("second").unwrap();
    let mut sampler = Sampler::builder()
        .with_audio_writer(Writer(1280))
        .with_track_bank(bank)
        .with_bpm(300.0)
        .build()
        .unwrap();
    let sender = sampler.sender();
    sender.send(SamplerMessage::ToggleTrack).unwrap();
    sender.send(SamplerMessage::Start).unwrap();
    record(&mut sampler.audio[0], 1);
    assert_eq!(sampler.playback_status().track.unwrap().id, first);
    sender.send(SamplerMessage::SetTrack(Some(second))).unwrap();
    record(&mut sampler.audio[0], 8);
    assert_eq!(sampler.playback_status().track.unwrap().id, second);

    sender.send(SamplerMessage::ToggleTrack).unwrap();
    assert!(sampler.playback_status().track_toggle_pending);
    record(&mut sampler.audio[0], 1);
    assert_eq!(sampler.playback_status().track.unwrap().id, second);
    sender.send(SamplerMessage::ToggleTrack).unwrap();
    assert!(!sampler.playback_status().track_toggle_pending);
    record(&mut sampler.audio[0], 7);
    assert_eq!(sampler.playback_status().track.unwrap().id, second);

    sender.send(SamplerMessage::ToggleTrack).unwrap();
    record(&mut sampler.audio[0], 8);
    assert!(sampler.playback_status().track.is_none());
    assert_eq!(
        sampler.playback_status().transport,
        crate::sampler::TransportState::Playing
    );
    sender.send(SamplerMessage::ToggleTrack).unwrap();
    record(&mut sampler.audio[0], 8);
    assert_eq!(sampler.playback_status().track.unwrap().id, second);
}

#[test]
fn transposes_stereo_with_the_shared_key_at_the_original_duration() {
    let wavs = TestWavs::new();
    let source_rate = 24_000;
    let output_rate = source_rate * 2;
    let source_frames = 24_000;
    let offset = 256;
    let frequencies = [440.0, 660.0];
    let pcm: Vec<i16> = (0..source_frames)
        .flat_map(|frame| {
            frequencies.map(|frequency| {
                let phase =
                    std::f64::consts::TAU * frequency * frame as f64 / f64::from(source_rate);
                (phase.sin() * 12_000.0) as i16
            })
        })
        .collect();
    let bank =
        TrackBank::from_test_files([wavs.track("stereo", source_rate, 2, &pcm, -offset)]).unwrap();
    let track = bank.id("stereo").unwrap();
    let queue = SamplerMessageQueue::new();
    for message in [
        SamplerMessage::StopGuide,
        SamplerMessage::SetKey(MusicalKey::B),
        SamplerMessage::SetTrack(Some(track)),
        SamplerMessage::SetClickVolume(0.0),
        SamplerMessage::Start,
    ] {
        queue.send(message).unwrap();
    }
    let mut sampler = Sampler::builder()
        .with_message_queue(queue.clone())
        .with_audio_writer(Writer(output_rate))
        .with_track_bank(bank)
        .with_bpm(300.0)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let callback = &mut sampler.audio[0];
    let first = record(callback, 128);
    queue
        .send(SamplerMessage::TonicPad(TonicPadMessage::SetKey(
            MusicalKey::G,
        )))
        .unwrap();
    let second = record(callback, 128);
    queue.send(SamplerMessage::SetKey(MusicalKey::A)).unwrap();
    let unshifted = record(callback, 3);
    queue.send(SamplerMessage::SetKey(MusicalKey::B)).unwrap();
    let duration = 2 * (source_frames + offset as usize);
    let remaining = duration - first.len() - second.len() - unshifted.len();
    let last = record(callback, remaining.div_ceil(BUFFER_FRAMES) + 1);

    for (audio, semitones) in [(&first, 2.0), (&second, -2.0)] {
        let window = &audio[4_096..16_096];
        for (channel, frequency) in frequencies.into_iter().enumerate() {
            let crossings = window
                .windows(2)
                .filter(|pair| pair[0][channel] <= 0.0 && pair[1][channel] > 0.0)
                .count();
            let measured = crossings as f64 * f64::from(output_rate) / window.len() as f64;
            let expected = frequency * 2.0_f64.powf(semitones / 12.0);
            assert!(
                (measured - expected).abs() < 5.0,
                "{measured} vs {expected}"
            );
        }
    }
    assert!(first[..offset as usize * 2]
        .iter()
        .all(|&frame| frame == [0.0; 2]));
    let unshifted_start = (first.len() + second.len() + 256) / 2 - offset as usize;
    assert_eq!(
        unshifted[256],
        std::array::from_fn(|channel| f32::from(pcm[unshifted_start * 2 + channel]) / 32768.0)
    );
    assert_ne!(last[remaining - 1], [0.0; 2]);
    assert!(last[remaining..].iter().all(|&frame| frame == [0.0; 2]));
}

#[test]
fn follows_live_bpm_on_the_next_downbeat_without_changing_the_selected_pitch() {
    let wavs = TestWavs::new();
    let rate = 48_000;
    let source_frames = 192_000;
    let pcm: Vec<i16> = (0..source_frames)
        .map(|frame| {
            let phase = std::f64::consts::TAU * 440.0 * frame as f64 / f64::from(rate);
            (phase.sin() * 12_000.0) as i16
        })
        .collect();
    let mut config = wavs.track("tempo", rate, 1, &pcm, 0);
    config.config.bpm = 120.0;
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("tempo").unwrap();
    let mut sampler = Sampler::builder()
        .with_audio_writer(Writer(rate))
        .with_track_bank(bank)
        .with_bpm(90.0)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let sender = sampler.sender();
    for message in [
        SamplerMessage::StopGuide,
        SamplerMessage::SetKey(MusicalKey::B),
        SamplerMessage::SetTrack(Some(track)),
        SamplerMessage::SetClickVolume(0.0),
        SamplerMessage::Start,
    ] {
        sender.send(message).unwrap();
    }

    let callback = &mut sampler.audio[0];
    let mut frames = record(callback, 64);
    sender.send(SamplerMessage::SetBpm(150.0)).unwrap();
    let second_bar = 128_000;
    let source_at_change = 96_000;
    let end = second_bar + (source_frames - source_at_change) * 4 / 5;
    frames.extend(record(
        callback,
        (end - frames.len()).div_ceil(BUFFER_FRAMES) + 1,
    ));
    for window in [&frames[2_000..14_000], &frames[140_000..152_000]] {
        let cycles = window
            .windows(2)
            .filter(|pair| pair[0][0] <= 0.0 && pair[1][0] > 0.0)
            .count();
        let measured = cycles as f64 * f64::from(rate) / window.len() as f64;
        let expected = 440.0 * 2.0_f64.powf(2.0 / 12.0);
        assert!(
            (measured - expected).abs() < 5.0,
            "{measured} vs {expected}"
        );
    }
    assert_ne!(frames[end - 1], [0.0; 2]);
    assert!(frames[end..].iter().all(|&frame| frame == [0.0; 2]));
}

#[test]
fn keeps_transposed_attacks_aligned_when_tempo_changes_with_a_section_jump_and_loop() {
    let wavs = TestWavs::new();
    let rate = 48_000;
    let bar = 38_400;
    let attack = 9_600;
    let destination = 21_600;
    let mut pcm = vec![0; bar * 2];
    for center in [attack, bar + destination] {
        for (frame, sample) in pcm.iter_mut().enumerate().skip(center - 1440).take(2880) {
            let time = (frame as f64 - center as f64) / f64::from(rate);
            let envelope = (-0.5 * (time / 0.006).powi(2)).exp();
            *sample = ((std::f64::consts::TAU * 440.0 * time).sin() * envelope * 16_000.0) as i16;
        }
    }
    let mut config = wavs.track("sections", rate, 1, &pcm, 0);
    config.config.bpm = 300.0;
    config.config.sections = ["Intro", "Verse"]
        .map(|name| TrackSection {
            name: name.into(),
            bars: 1,
        })
        .into();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("sections").unwrap();
    let mut sampler = Sampler::builder()
        .with_audio_writer(Writer(rate))
        .with_track_bank(bank)
        .with_bpm(240.0)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let sender = sampler.sender();
    for message in [
        SamplerMessage::SetKey(MusicalKey::C),
        SamplerMessage::SetTrack(Some(track)),
        SamplerMessage::SetClickVolume(0.0),
        SamplerMessage::SetGuideVolume(0.0),
        SamplerMessage::Start,
    ] {
        sender.send(message).unwrap();
    }
    let callback = &mut sampler.audio[0];
    let mut frames = record(callback, 1);
    let first_bar = 48_000;
    let loop_bar = 30_720;
    frames.extend(record(
        callback,
        (first_bar * 2 - frames.len()) / BUFFER_FRAMES,
    ));
    for message in [
        SamplerMessage::ApplyChanges(NextBarChange {
            id: 1,
            section: Some(SectionJump {
                index: 1,
                looping: true,
            }),
            ..NextBarChange::default()
        }),
        SamplerMessage::SetBpm(375.0),
    ] {
        sender.send(message).unwrap();
    }
    frames.extend(record(callback, loop_bar * 2 / BUFFER_FRAMES));
    let (count_in, playback) = frames.split_at(first_bar);
    let (intro, loops) = playback.split_at(first_bar);
    assert!(count_in.iter().all(|&frame| frame == [0.0; 2]));
    for (audio, expected) in
        std::iter::once((intro, 12_000)).chain(loops.chunks_exact(loop_bar).zip([17_280; 2]))
    {
        let energy: f64 = audio.iter().map(|frame| f64::from(frame[0]).powi(2)).sum();
        let center = audio
            .iter()
            .enumerate()
            .map(|(index, frame)| index as f64 * f64::from(frame[0]).powi(2))
            .sum::<f64>()
            / energy;
        assert!(energy > 1.0);
        assert!(
            (center - expected as f64).abs() < 480.0,
            "attack at {center}"
        );
    }
}

#[test]
fn aligns_the_source_offset_at_start_and_keeps_clicking_after_eof() {
    let wavs = TestWavs::new();
    let mut config = wavs.track("test", 1_000, 2, &[0, 0, 4096, -4096, 8192, -8192], 201);
    config.config.offset_beats_till_first_bar = -1;
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("test").unwrap();
    let metadata = bank.configs().next().unwrap();
    assert_eq!(
        (
            metadata.bpm,
            metadata.key,
            metadata.offset_frames_till_first_beat,
            metadata.offset_beats_till_first_bar
        ),
        (300.0, MusicalKey::A, 201, -1)
    );
    let queue = SamplerMessageQueue::new();
    queue.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    let mut sampler = Sampler::builder()
        .with_message_queue(queue.clone())
        .with_audio_writer(Writer(1_000))
        .with_track_bank(bank)
        .with_bpm(300.0)
        .with_click_mode(ClickMode::Hard)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let callback = &mut sampler.audio[0];
    assert_eq!(record(callback, 1), vec![[0.0; 2]; BUFFER_FRAMES]);
    queue.send(SamplerMessage::Start).unwrap();
    let frames = record(callback, 8);
    assert_eq!(frames[0], [0.75; 2]);
    assert_eq!(frames[800], [0.625, 0.375]);
    assert_eq!(frames[801], [0.25, -0.25]);
    assert_eq!(frames[802], [0.0; 2]);
    assert_eq!(frames[900], [0.5; 2]);
}

#[test]
fn adjusts_track_volume_without_muting_the_click_or_holding_position() {
    let wavs = TestWavs::new();
    let mut pcm = vec![8192; BUFFER_FRAMES * 3];
    pcm[BUFFER_FRAMES * 2..].fill(16384);
    let bank = TrackBank::from_test_files([wavs.track("test", 1_280, 1, &pcm, 0)]).unwrap();
    let track = bank.id("test").unwrap();
    let queue = SamplerMessageQueue::new();
    for message in [
        SamplerMessage::StopGuide,
        SamplerMessage::SetTrackVolume(0.5),
        SamplerMessage::SetTrack(Some(track)),
        SamplerMessage::Start,
    ] {
        queue.send(message).unwrap();
    }
    let mut sampler = Sampler::builder()
        .with_message_queue(queue)
        .with_audio_writer(Writer(1_280))
        .with_track_bank(bank)
        .with_bpm(300.0)
        .with_click_mode(ClickMode::Hard)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let sender = sampler.sender();
    let callback = &mut sampler.audio[0];
    assert_eq!(record(callback, 1)[..2], [[0.625; 2], [0.125; 2]]);

    sender.send(SamplerMessage::SetTrackVolume(0.0)).unwrap();
    assert_eq!(record(callback, 1)[..2], [[0.5; 2], [0.0; 2]]);

    sender.send(SamplerMessage::SetTrackVolume(1.0)).unwrap();
    assert_eq!(record(callback, 1)[..2], [[1.0; 2], [0.5; 2]]);
}

#[test]
fn negative_sample_and_beat_offsets_delay_the_track() {
    let wavs = TestWavs::new();
    let mut config = wavs.track("test", 640, 1, &[8192, 16384], -33);
    config.config.offset_beats_till_first_bar = -1;
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("test").unwrap();
    let mut sampler = Sampler::builder()
        .with_audio_writer(Writer(1_280))
        .with_track_bank(bank)
        .with_bpm(300.0)
        .with_click_mode(ClickMode::Hard)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let sender = sampler.sender();
    sender.send(SamplerMessage::StopGuide).unwrap();
    sender.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    sender.send(SamplerMessage::Start).unwrap();
    let frames = record(&mut sampler.audio[0], 3);
    assert_eq!(frames[0], [0.5; 2]);
    assert_eq!(frames[321..324], [[0.0; 2], [0.25; 2], [0.375; 2]]);
}

#[test]
fn switches_restarts_and_clears_on_the_downbeat() {
    let wavs = TestWavs::new();
    let first = wavs.track("first", 1_000, 1, &vec![4096; 2_000], 0);
    let mut second_pcm = vec![8192; 2_000];
    second_pcm[3] = 12288;
    let second = wavs.track("second", 1_000, 1, &second_pcm, 3);
    let bank = TrackBank::from_test_files([first, second]).unwrap();
    let first = bank.id("first").unwrap();
    let second = bank.id("second").unwrap();
    let mut sampler = Sampler::builder()
        .with_track_bank(bank)
        .with_audio_writer(Writer(1_000))
        .with_bpm(300.0)
        .with_click_mode(ClickMode::Hard)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let sender = sampler.sender();
    sender.send(SamplerMessage::StopGuide).unwrap();
    sender.send(SamplerMessage::SetTrack(Some(first))).unwrap();
    sender.send(SamplerMessage::Start).unwrap();
    let callback = &mut sampler.audio[0];
    let mut frames = record(callback, 1);
    sender.send(SamplerMessage::SetTrack(Some(second))).unwrap();
    frames.extend(record(callback, 6));
    assert_eq!(frames[0], [0.625; 2]);
    assert_eq!(frames[799], [0.125; 2]);
    assert_eq!(frames[800], [0.75; 2]);
    assert_eq!(frames[801], [0.25; 2]);

    sender.send(SamplerMessage::SetTrack(None)).unwrap();
    sender.send(SamplerMessage::SetTrack(Some(second))).unwrap();
    frames.extend(record(callback, 6));
    assert_eq!(frames[1599], [0.25; 2]);
    assert_eq!(frames[1600], [0.75; 2]);

    sender.send(SamplerMessage::SetTrack(None)).unwrap();
    frames.extend(record(callback, 6));
    assert_eq!(frames[2399], [0.25; 2]);
    assert_eq!(frames[2400], [0.5; 2]);
    assert_eq!(frames[2401], [0.0; 2]);

    sender.send(SamplerMessage::SetTrack(Some(first))).unwrap();
    frames.extend(record(callback, 7));
    assert_eq!(frames[3201], [0.125; 2]);
    sender.send(SamplerMessage::SetTrack(Some(second))).unwrap();
    sender.send(SamplerMessage::Stop).unwrap();
    frames.extend(record(callback, 6));
    assert_eq!(frames[3999], [0.125; 2]);
    assert!(frames[4000..].iter().all(|&frame| frame == [0.0; 2]));
    assert_eq!(
        sampler.listen().unwrap().into_iter().last(),
        Some(SamplerEvent::Stopped)
    );
}

#[test]
fn resamples_the_track_and_preserves_split_click_and_guide_routes() {
    let wavs = TestWavs::new();
    let config = wavs.track("test", 640, 1, &[0, 8192, 16384], 1);
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("test").unwrap();
    let queue = SamplerMessageQueue::new();
    queue.send(SamplerMessage::SetClickWriter(1)).unwrap();
    queue.send(SamplerMessage::SetGuideWriter(1)).unwrap();
    queue.send(SamplerMessage::CountIn).unwrap();
    queue.send(SamplerMessage::Start).unwrap();
    let mut sampler = Sampler::builder()
        .with_message_queue(queue.clone())
        .with_audio_writers(vec![Writer(1_280), Writer(2_560)])
        .with_track_bank(bank)
        .with_bpm(300.0)
        .with_click_mode(ClickMode::Hard)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let mut backing = record(&mut sampler.audio[0], 1);
    queue.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    backing.extend(record(&mut sampler.audio[0], 16));
    let overlays = record(&mut sampler.audio[1], 17);
    assert_eq!(
        backing.iter().position(|&frame| frame != [0.0; 2]),
        Some(2047)
    );
    assert_eq!(
        backing[2048..2053],
        [[0.25; 2], [0.375; 2], [0.5; 2], [0.5; 2], [0.0; 2]]
    );
    assert_eq!(overlays[0], [0.5; 2]);
    assert_eq!(overlays[1], [0.0; 2]);
    assert_eq!(overlays[2048], [0.75; 2]);
}

#[test]
fn reroutes_a_playing_track_on_the_next_rendered_buffer() {
    let wavs = TestWavs::new();
    let bank = TrackBank::from_test_files([wavs.track("song", 1_000, 1, &[4096; 512], 0)]).unwrap();
    let track = bank.id("song").unwrap();
    let mut sampler = Sampler::builder()
        .with_audio_writers(vec![Writer(1_000), Writer(1_000)])
        .with_track_bank(bank)
        .with_bpm(300.0)
        .build()
        .unwrap();
    let sender = sampler.sender();
    sender.send(SamplerMessage::SetClickVolume(0.0)).unwrap();
    sender.send(SamplerMessage::StopGuide).unwrap();
    sender.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    sender.send(SamplerMessage::Start).unwrap();
    assert_eq!(
        record(&mut sampler.audio[0], 1),
        [[0.125; 2]; BUFFER_FRAMES]
    );
    assert_eq!(record(&mut sampler.audio[1], 1), [[0.0; 2]; BUFFER_FRAMES]);
    assert_eq!(
        sender
            .send(SamplerMessage::SetTrackWriter(2))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    sender.send(SamplerMessage::SetTrackWriter(1)).unwrap();
    assert_eq!(record(&mut sampler.audio[0], 1), [[0.0; 2]; BUFFER_FRAMES]);
    assert_eq!(
        record(&mut sampler.audio[1], 1),
        [[0.125; 2]; BUFFER_FRAMES]
    );
}

#[test]
fn applies_a_live_change_on_one_downbeat_and_reports_an_invalid_jump() {
    let wavs = TestWavs::new();
    let mut pcm = [0; 1_400];
    pcm[600..1_200].fill(8192);
    let mut config = wavs.track("song", 1_000, 1, &pcm, 0);
    config.config.sections = ["Intro", "Verse"]
        .map(|name| TrackSection {
            name: name.into(),
            bars: 1,
        })
        .into();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("song").unwrap();
    let mut sampler = Sampler::builder()
        .with_audio_writer(Writer(1_000))
        .with_track_bank(bank)
        .with_bpm(240.0)
        .with_click_mode(ClickMode::Hard)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let events = sampler.listen().unwrap();
    assert!(sampler.listen().is_none());
    let sender = sampler.sender();
    sender.send(SamplerMessage::SetClickVolume(0.0)).unwrap();
    sender.send(SamplerMessage::StopGuide).unwrap();
    sender.send(SamplerMessage::Start).unwrap();
    assert_eq!(events.try_recv(), Ok(SamplerEvent::Playing));
    let mut frames = record(&mut sampler.audio[0], 1);
    let change = SamplerMessage::ApplyChanges(NextBarChange {
        id: 7,
        bpm: Some(300.0),
        meter: Some(Meter::SixEight),
        click_mode: Some(ClickMode::Weighted),
        track: Some(TrackSelection::Select(track)),
        section: Some(SectionJump {
            index: 1,
            looping: true,
        }),
    });
    sender.send(change).unwrap();
    assert_eq!(
        sender.send(change).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    frames.extend(record(&mut sampler.audio[0], 6));
    assert_eq!(events.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty));
    frames.extend(record(&mut sampler.audio[0], 1));
    assert_eq!(
        events.try_recv(),
        Ok(SamplerEvent::NextBarApplied { id: 7 })
    );
    assert_eq!(
        events.try_recv(),
        Ok(SamplerEvent::SectionChanged {
            section: Some((track, 1))
        })
    );
    assert!(frames[..1_000].iter().all(|&frame| frame == [0.0; 2]));
    assert_eq!(frames[1_000], [0.0; 2]);
    assert!(frames[1_001][0] > 0.0);
    assert_eq!(frames[1_005], [0.25; 2]);
    assert_eq!(
        sampler.controls.audio().unwrap().click_mode(),
        ClickMode::Weighted
    );

    sender
        .send(SamplerMessage::ApplyChanges(NextBarChange {
            id: 8,
            bpm: Some(240.0),
            meter: Some(Meter::FourFourEighths),
            track: Some(TrackSelection::Select(track)),
            section: Some(SectionJump {
                index: 99,
                looping: false,
            }),
            ..NextBarChange::default()
        }))
        .unwrap();
    frames.extend(record(&mut sampler.audio[0], 5));
    assert_eq!(
        events.try_recv(),
        Ok(SamplerEvent::NextBarSkipped {
            id: 8,
            reason: SectionJumpError::UnknownSection
        })
    );
    assert_eq!(sampler.controls.bpm(), 300.0);
    assert_eq!(sampler.controls.audio().unwrap().meter(), Meter::SixEight);
    assert_eq!(frames[1_599..1_602], [[0.25; 2]; 3]);

    sender.send(SamplerMessage::SetSectionLoop(false)).unwrap();
    sender.send(SamplerMessage::JumpToSection(0)).unwrap();
    frames.extend(record(&mut sampler.audio[0], 7));
    assert_eq!(
        events.try_recv(),
        Ok(SamplerEvent::SectionJumped { index: 0 })
    );
    assert_eq!(
        events.try_recv(),
        Ok(SamplerEvent::SectionChanged {
            section: Some((track, 0))
        })
    );
}

#[test]
fn plays_track_section_count_ins_and_resets_the_sequence_on_restart() {
    let wavs = TestWavs::new();
    let config = wavs.track("song", 1_000, 1, &[0; 5_000], 0);
    let cue = wavs.track("verse-1", 1_000, 1, &[4096], 0);
    let cues = CueBank::load([CueConfig {
        id: cue.config.id,
        path: cue.path,
    }])
    .unwrap();
    let verse = TrackSection {
        name: " (VERSE__1!) ".into(),
        bars: 2,
    };
    let sections = vec![
        verse.clone(),
        TrackSection {
            name: "Chorus".into(),
            bars: 1,
        },
        verse,
    ];
    let bank = TrackBank::from_test_files([TestTrackConfig {
        config: TrackConfig {
            sections: sections.clone(),
            ..config.config
        },
        path: config.path,
    }])
    .unwrap();
    let track = bank.id("song").unwrap();
    assert_eq!(bank.configs().next().unwrap().sections, sections);
    assert_eq!(bank.sections(track), Some(sections.as_slice()));

    let queue = SamplerMessageQueue::new();
    queue.send(SamplerMessage::SetClickVolume(0.0)).unwrap();
    queue.send(SamplerMessage::Start).unwrap();
    let mut sampler = Sampler::builder()
        .with_message_queue(queue.clone())
        .with_audio_writer(Writer(1_000))
        .with_track_bank(bank)
        .with_cue_bank(cues)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .with_bpm(300.0)
        .with_click_mode(ClickMode::Hard)
        .build()
        .unwrap();
    let callback = &mut sampler.audio[0];
    let mut frames = record(callback, 1);
    queue.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    frames.extend(record(callback, 23));
    queue.send(SamplerMessage::CountIn).unwrap();
    frames.extend(record(callback, 8));
    queue.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    frames.extend(record(callback, 7));
    queue.send(SamplerMessage::SetTrack(None)).unwrap();
    frames.extend(record(callback, 20));
    let spoken: Vec<_> = frames
        .iter()
        .enumerate()
        .filter_map(|(index, frame)| (frame[0] != 0.0).then_some((index, frame[0])))
        .collect();
    assert_eq!(
        spoken,
        [(800, 0.125), (2400, 0.25), (3200, 0.25), (4800, 0.125)]
    );
}

#[test]
fn plays_a_section_count_in_before_the_configured_first_beat() {
    let wavs = TestWavs::new();
    let pcm = [vec![4096; 800], vec![8192; 1_600]].concat();
    let mut config = wavs.track("song", 1_000, 1, &pcm, 800);
    config.config.sections = [TrackSection {
        name: "Intro".into(),
        bars: 1,
    }]
    .into();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("song").unwrap();
    let queue = SamplerMessageQueue::new();
    queue.send(SamplerMessage::SetClickVolume(0.0)).unwrap();
    queue.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    queue.send(SamplerMessage::Start).unwrap();
    let mut sampler = Sampler::builder()
        .with_message_queue(queue)
        .with_audio_writer(Writer(1_000))
        .with_track_bank(bank)
        .with_bpm(300.0)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .with_click_mode(ClickMode::Hard)
        .build()
        .unwrap();

    let frames = record(&mut sampler.audio[0], 8);

    assert_eq!(frames[0], [0.375; 2]);
    assert_eq!(frames[100], [0.125; 2]);
    assert_eq!(frames[800], [0.25; 2]);
    assert_eq!(frames[900], [0.25; 2]);
    assert_eq!(
        sampler.playback_status().track.unwrap().phase,
        TrackPhase::Section
    );
}

#[test]
fn generated_count_in_aligns_the_track_anchor_to_the_next_downbeat() {
    const BAR_FRAMES: usize = 96_000;
    const BEAT_FRAMES: usize = BAR_FRAMES / 4;
    let wavs = TestWavs::new();
    for (
        offset_frames_till_first_beat,
        offset_beats_till_first_bar,
        has_sections,
        manual_count_in,
        count_in_start,
        audio_start,
    ) in [
        (0, 0, true, false, 0, BAR_FRAMES),
        (23_000, 0, true, false, 0, BAR_FRAMES - 23_000),
        (23_000, 0, false, false, 0, BAR_FRAMES - 23_000),
        (84_000, 0, true, false, 0, BAR_FRAMES - 84_000),
        (23_000, 1, true, false, 0, BAR_FRAMES - 47_000),
        (-23_000, 0, true, false, 0, BAR_FRAMES + 23_000),
        (96_000, 0, true, true, 0, 0),
        (110_000, 0, true, true, BAR_FRAMES, 2 * BAR_FRAMES - 110_000),
    ] {
        let anchor =
            offset_frames_till_first_beat + offset_beats_till_first_bar * BEAT_FRAMES as i64;
        let mut pcm = vec![4096; anchor.max(0) as usize + BAR_FRAMES];
        if anchor > 0 {
            pcm[anchor as usize] = 8192;
        }
        let mut config = wavs.track("generated", 48_000, 1, &pcm, offset_frames_till_first_beat);
        config.config.bpm = 120.0;
        config.config.offset_beats_till_first_bar = offset_beats_till_first_bar;
        if has_sections {
            config.config.sections.push(TrackSection {
                name: "Intro".into(),
                bars: 2,
            });
        }
        let bank = TrackBank::from_test_files([config]).unwrap();
        let cue = || Sample::from_samples(vec![0.25; 2]).unwrap();
        let mut sampler = Sampler::builder()
            .with_audio_writer(Writer(48_000))
            .with_track_bank(bank)
            .with_bpm(120.0)
            .with_count_in_cue("one", cue())
            .with_count_in_cue("two", cue())
            .with_count_in_cue("three", cue())
            .with_count_in_cue("four", cue())
            .build()
            .unwrap();
        let controller = sampler.get_controller();
        controller.set_click_volume(0.0).unwrap();
        controller.start_guide().unwrap();
        if manual_count_in {
            controller
                .play_track_with_key_and_bpm(
                    "generated".into(),
                    MusicalKey::A,
                    120.0,
                    Meter::FourFourEighths,
                    true,
                    true,
                )
                .unwrap();
        } else {
            controller.play_track("generated".into()).unwrap();
        }
        let end = audio_start.max(count_in_start + BAR_FRAMES) + 1;
        let frames = record(&mut sampler.audio[0], end.div_ceil(BUFFER_FRAMES));
        for (frame, actual) in frames[..end].iter().enumerate() {
            let guide = if (count_in_start..count_in_start + BAR_FRAMES).contains(&frame)
                && (frame - count_in_start) % BEAT_FRAMES == 0
            {
                0.25
            } else {
                0.0
            };
            let audio = if frame < audio_start {
                0.0
            } else if anchor > 0 && frame == count_in_start + BAR_FRAMES {
                0.25
            } else {
                0.125
            };
            assert_eq!(
                *actual,
                [guide + audio; 2],
                "offset {offset_frames_till_first_beat}, frame {frame}"
            );
        }
        let status = sampler.playback_status().track.unwrap();
        assert_eq!(
            status.section.map(|section| section.index),
            has_sections.then_some(0)
        );
    }
}

#[test]
fn section_track_counts_in_before_its_offset_anchor() {
    const BAR_FRAMES: usize = 96_000;
    const OFFSET: i64 = 84_000;
    let wavs = TestWavs::new();
    let mut config = wavs.track(
        "guided",
        48_000,
        1,
        &vec![1_024; OFFSET as usize + BAR_FRAMES + 1],
        OFFSET,
    );
    config.config.bpm = 120.0;
    config.config.sections = vec![TrackSection {
        name: "Intro".into(),
        bars: 1,
    }];
    let bank = TrackBank::from_test_files([config]).unwrap();
    let cue = || Sample::from_samples(vec![0.5; 2]).unwrap();
    let count = |value| Sample::from_samples(vec![value; 2]).unwrap();
    let cues = CueBank::from_sample(
        CueConfig {
            id: "intro".into(),
            path: "intro.wav".into(),
        },
        cue(),
    )
    .unwrap();
    let mut sampler = Sampler::builder()
        .with_audio_writer(Writer(48_000))
        .with_track_bank(bank)
        .with_cue_bank(cues)
        .with_bpm(120.0)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .with_count_in_cue("two", count(0.125))
        .with_count_in_cue("three", count(0.1875))
        .with_count_in_cue("four", count(0.25))
        .build()
        .unwrap();
    let controller = sampler.get_controller();
    controller.set_click_volume(0.0).unwrap();
    controller.set_track(Some("guided".into())).unwrap();
    controller.start().unwrap();

    let frames = record(
        &mut sampler.audio[0],
        (BAR_FRAMES + 1).div_ceil(BUFFER_FRAMES),
    );

    assert_eq!(frames[0], [0.5; 2]);
    assert_eq!(frames[BAR_FRAMES - OFFSET as usize - 1], [0.0; 2]);
    assert_eq!(frames[BAR_FRAMES - OFFSET as usize], [0.03125; 2]);
    assert_eq!(frames[24_000], [0.15625; 2]);
    assert_eq!(frames[48_000], [0.21875; 2]);
    assert_eq!(frames[72_000], [0.28125; 2]);
    assert_eq!(frames[BAR_FRAMES], [0.03125; 2]);
}

#[test]
fn loops_the_current_section_until_disabled() {
    let wavs = TestWavs::new();
    let pcm = [
        vec![4096; 800],
        vec![8192; 800],
        vec![12288; 800],
        vec![16384; 1600],
    ]
    .concat();
    let mut config = wavs.track("song", 1_000, 1, &pcm, 0);
    config.config.sections = [("Intro", 1), ("Verse", 2), ("Chorus", 2)]
        .map(|(name, bars)| TrackSection {
            name: name.into(),
            bars,
        })
        .into();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("song").unwrap();
    let mut sampler = Sampler::builder()
        .with_track_bank(bank)
        .with_audio_writer(Writer(1_000))
        .with_bpm(300.0)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let sender = sampler.sender();
    sender.send(SamplerMessage::SetClickVolume(0.0)).unwrap();
    sender.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    sender.send(SamplerMessage::Start).unwrap();
    let callback = &mut sampler.audio[0];
    let mut frames = record(callback, 13);
    sender.send(SamplerMessage::SetSectionLoop(true)).unwrap();
    frames.extend(record(callback, 30));
    sender.send(SamplerMessage::SetSectionLoop(false)).unwrap();
    frames.extend(record(callback, 12));

    let verse = &frames[1600..3200];
    assert_eq!(verse[0], [0.25; 2]);
    assert_eq!(verse[1], [0.25; 2]);
    assert_eq!(verse[800], [0.625; 2]);
    assert!(frames[3200..4000].iter().all(|&frame| frame == [0.5; 2]));
    assert_eq!(frames[4000], [0.75; 2]);
    assert!(frames[4001..4800].iter().all(|&frame| frame == [0.5; 2]));
    assert_eq!(&frames[3200..4000], &frames[4800..5600]);
}

#[test]
fn counts_in_on_the_eighth_bar_and_plays_the_entire_chorus_loop() {
    let wavs = TestWavs::new();
    let bar_frames = 800;
    let pcm: Vec<_> = (1..=10)
        .flat_map(|bar| vec![bar * 1024; bar_frames])
        .collect();
    let mut config = wavs.track("song", 1_000, 1, &pcm, 0);
    config.config.bpm = 300.0;
    config.config.sections = [("Verse", 1), ("Chorus", 8), ("Ending", 1)]
        .map(|(name, bars)| TrackSection {
            name: name.into(),
            bars,
        })
        .into();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("song").unwrap();
    let cue = wavs.track("chorus", 1_000, 1, &[8192], 0);
    let cues = CueBank::load([CueConfig {
        id: cue.config.id,
        path: cue.path,
    }])
    .unwrap();
    let queue = SamplerMessageQueue::new();
    for message in [
        SamplerMessage::SetClickVolume(0.0),
        SamplerMessage::ApplyChanges(NextBarChange {
            id: 1,
            track: Some(TrackSelection::Select(track)),
            section: Some(SectionJump {
                index: 1,
                looping: true,
            }),
            ..NextBarChange::default()
        }),
        SamplerMessage::Start,
    ] {
        queue.send(message).unwrap();
    }
    let mut sampler = Sampler::builder()
        .with_message_queue(queue.clone())
        .with_audio_writer(Writer(1_000))
        .with_track_bank(bank)
        .with_cue_bank(cues)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .with_bpm(300.0)
        .build()
        .unwrap();
    let mut frames = record(&mut sampler.audio[0], 1);
    queue.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    frames.extend(record(
        &mut sampler.audio[0],
        (18 * bar_frames).div_ceil(BUFFER_FRAMES) - 1,
    ));
    assert!(frames[..bar_frames].iter().all(|&frame| frame == [0.0; 2]));
    for (bar, audio) in frames[bar_frames..18 * bar_frames]
        .chunks_exact(bar_frames)
        .enumerate()
    {
        let backing = (bar % 8 + 2) as f32 / 32.0;
        let guide = if bar == 0 || bar % 8 == 7 { 0.25 } else { 0.0 };
        let (downbeat, steady_start) = match bar {
            0 => (0.0, 4),
            8 | 16 => (9.0 / 32.0, 4),
            _ => (backing, 1),
        };
        assert_eq!(audio[0], [downbeat + guide; 2], "chorus bar {bar}");
        assert!(audio[steady_start..]
            .iter()
            .all(|&frame| frame == [backing; 2]));
    }
}

#[test]
fn counts_in_before_sections_and_loops_only_the_chorus_audio() {
    let wavs = TestWavs::new();
    let bar_frames = 800;
    let pcm: Vec<_> = (1..=14)
        .flat_map(|bar| vec![bar * 512; bar_frames])
        .collect();
    let mut config = wavs.track("song", 1_000, 1, &pcm, 0);
    config.config.bpm = 300.0;
    config.config.sections = [("Intro", 2), ("Verse", 2), ("Chorus", 8), ("Ending", 1)]
        .map(|(name, bars)| TrackSection {
            name: name.into(),
            bars,
        })
        .into();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("song").unwrap();
    let cues = CueBank::load(
        [
            ("intro", 4096),
            ("verse", 8192),
            ("chorus", 12288),
            ("ending", 16384),
        ]
        .map(|(id, sample)| {
            let cue = wavs.track(id, 1_000, 1, &[sample], 0);
            CueConfig {
                id: cue.config.id,
                path: cue.path,
            }
        }),
    )
    .unwrap();
    let mut sampler = Sampler::builder()
        .with_audio_writer(Writer(1_000))
        .with_track_bank(bank)
        .with_cue_bank(cues)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .with_bpm(300.0)
        .build()
        .unwrap();
    let sender = sampler.sender();
    sender.send(SamplerMessage::SetClickVolume(0.0)).unwrap();
    sender.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    sender.send(SamplerMessage::Start).unwrap();
    let callback = &mut sampler.audio[0];
    let mut frames = Vec::new();
    let mut record_through_downbeat = |bar: usize| {
        let target = bar_frames * bar + 1;
        let buffers = (target - frames.len()).div_ceil(BUFFER_FRAMES);
        frames.extend(record(callback, buffers));
    };
    record_through_downbeat(5);
    sender.send(SamplerMessage::SetSectionLoop(true)).unwrap();
    record_through_downbeat(13);

    let bars = [
        ([0.125; 2], [0.0; 2]),
        ([0.015625; 2], [0.015625; 2]),
        ([0.28125; 2], [0.03125; 2]),
        ([0.046875; 2], [0.046875; 2]),
        ([0.4375; 2], [0.0625; 2]),
        ([0.078125; 2], [0.078125; 2]),
        ([0.09375; 2], [0.09375; 2]),
        ([0.109375; 2], [0.109375; 2]),
        ([0.125; 2], [0.125; 2]),
        ([0.140625; 2], [0.140625; 2]),
        ([0.15625; 2], [0.15625; 2]),
        ([0.171875; 2], [0.171875; 2]),
        ([0.5625; 2], [0.1875; 2]),
    ];
    for (bar, (downbeat, backing)) in bars.into_iter().enumerate() {
        let audio = &frames[bar * bar_frames..(bar + 1) * bar_frames];
        assert_eq!(audio[0], downbeat, "bar {bar}");
        assert!(
            audio[1..].iter().all(|&frame| frame == backing),
            "bar {bar}"
        );
    }
    assert_eq!(frames[13 * bar_frames], [0.1875; 2]);
}

#[test]
fn loops_a_section_that_ends_at_the_end_of_the_wav() {
    let wavs = TestWavs::new();
    let pcm = [[8192, -8192]; 200]
        .into_iter()
        .chain([[-8192, 8192]; 200])
        .flatten()
        .collect::<Vec<_>>();
    let mut config = wavs.track("song", 500, 2, &pcm, 0);
    config.config.sections = vec![TrackSection {
        name: "Ending".into(),
        bars: 1,
    }];
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("song").unwrap();
    let mut sampler = Sampler::builder()
        .with_track_bank(bank)
        .with_audio_writer(Writer(1_000))
        .with_bpm(300.0)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let sender = sampler.sender();
    sender.send(SamplerMessage::SetClickVolume(0.0)).unwrap();
    sender.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    sender.send(SamplerMessage::Start).unwrap();
    let callback = &mut sampler.audio[0];
    let mut frames = record(callback, 6);
    sender.send(SamplerMessage::SetSectionLoop(true)).unwrap();
    frames.extend(record(callback, 7));
    sender.send(SamplerMessage::SetSectionLoop(false)).unwrap();
    frames.extend(record(callback, 6));

    assert_eq!(frames[1599], [-0.25, 0.25]);
    assert_eq!(frames[1600], [0.0, 0.5]);
    assert_eq!(
        frames[1601..1605],
        [-0.171875, 0.0, 0.171875, 0.25].map(|left| [left, -left])
    );
    assert!(frames[1605..2400] == frames[805..1600]);
    assert!(frames[2400..].iter().all(|&frame| frame == [0.0; 2]));
}

#[test]
fn section_jump_disables_loop_and_latest_request_wins() {
    let wavs = TestWavs::new();
    let mut config = wavs.track("song", 1280, 1, &[100; 8192], 0);
    config.config.sections = ["Intro", "VERSE_1 (repeat)", "Ending"]
        .map(|name| TrackSection {
            name: name.into(),
            bars: 1,
        })
        .into();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("song").unwrap();
    let mut sampler = Sampler::builder()
        .with_track_bank(bank)
        .with_audio_writer(Writer(1280))
        .with_bpm(300.0)
        .build()
        .unwrap();
    let events = sampler.listen().unwrap();
    let sender = sampler.sender();
    sender.send(SamplerMessage::SetTrack(Some(track))).unwrap();
    sender.send(SamplerMessage::Start).unwrap();
    record(&mut sampler.audio[0], 1);
    record(&mut sampler.audio[0], 8);
    events.try_iter().for_each(drop);

    sender.send(SamplerMessage::SetSectionLoop(true)).unwrap();
    record(&mut sampler.audio[0], 8);
    assert!(
        sampler
            .playback_status()
            .track
            .unwrap()
            .section
            .unwrap()
            .looping
    );

    sender.send(SamplerMessage::JumpToSection(2)).unwrap();
    sender.send(SamplerMessage::JumpToSection(1)).unwrap();
    record(&mut sampler.audio[0], 8);
    let jumped = sampler.playback_status().track.unwrap().section.unwrap();
    assert_eq!((jumped.index, jumped.looping), (1, false));
    assert!(events
        .try_iter()
        .any(|event| event == SamplerEvent::SectionJumped { index: 1 }));
}

#[test]
fn crossfades_to_a_scheduled_section_over_the_count_in_bar() {
    let wavs = TestWavs::new();
    let pcm = [
        vec![4096; 1_600],
        vec![8192; 1_600],
        vec![12288; 1_600],
        vec![16384; 1_600],
    ]
    .concat();
    let mut config = wavs.track("song", 1_000, 1, &pcm, 0);
    config.config.sections = ["Intro", "Verse", "Bridge", "Ending"]
        .map(|name| TrackSection {
            name: name.into(),
            bars: 2,
        })
        .into();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("song").unwrap();
    let meter = Meter::FourFourEighths;
    let mut player = TrackPlayer::new(bank, 1_000, None);
    let mut manual_count_in = None;
    player.select(Some(track), 300.0, meter, &mut manual_count_in, false);
    let cursor = player.cursor.as_mut().unwrap();
    cursor.lead_in_pending = false;
    cursor.position = TrackPosition {
        frame: 0,
        fraction: 0,
    };
    cursor.start_section(2, false);

    for _ in 0..800 {
        assert_eq!(player.next_frame(), Some([0.125; 2]));
    }

    player.schedule_jump_to_section(3);
    let (count_in, event) = player.count_in_at_downbeat(None, meter);
    assert!(count_in.is_some());
    assert_eq!(event, None);
    assert_eq!(
        player.section_crossfade.as_ref().map(|fade| fade.frames),
        Some(800)
    );

    let fade = (0..800)
        .map(|_| player.next_frame().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(fade[0], [0.125; 2]);
    assert_eq!(fade[799], [0.375; 2]);
    let progress = 400.0_f32 / 799.0;
    let expected_midpoint =
        0.125 * (progress * FRAC_PI_2).cos() + 0.375 * (progress * FRAC_PI_2).sin();
    assert!((fade[400][0] - expected_midpoint).abs() < 0.00001);
    assert!(player.section_crossfade.is_none());
    assert_eq!(player.cursor.as_ref().unwrap().position.frame, 4_800);

    let (count_in, event) = player.count_in_at_downbeat(None, meter);
    assert!(count_in.is_none());
    assert_eq!(event, Some(SamplerEvent::SectionJumped { index: 3 }));
    assert_eq!(player.next_frame(), Some([0.5; 2]));
}

#[test]
fn queues_a_looping_section_jump_with_track_tempo_meter_and_offset() {
    let wavs = TestWavs::new();
    let mut pcm = vec![0; 1400];
    pcm[760] = 8192;
    pcm[761] = 16384;
    pcm[764] = 4096;
    let mut config = wavs.track("song", 1_000, 1, &pcm, 160);
    config.config.sections = ["Intro", "Verse"]
        .map(|name| TrackSection {
            name: name.into(),
            bars: 1,
        })
        .into();
    let bank = TrackBank::from_test_files([config]).unwrap();
    let track = bank.id("song").unwrap();
    let messages = SamplerMessageQueue::new();
    for message in [
        SamplerMessage::SetClickVolume(0.0),
        SamplerMessage::ApplyChanges(NextBarChange {
            id: 1,
            track: Some(TrackSelection::Select(track)),
            section: Some(SectionJump {
                index: 1,
                looping: true,
            }),
            ..NextBarChange::default()
        }),
        SamplerMessage::Start,
    ] {
        messages.send(message).unwrap();
    }
    let mut sampler = Sampler::builder()
        .with_message_queue(messages.clone())
        .with_track_bank(bank)
        .with_audio_writer(Writer(1_000))
        .with_bpm(300.0)
        .with_meter(Meter::SixEight)
        .with_click_samples(click_samples())
        .with_count_in_cue("one", Sample::from_samples(vec![0.25; 2]).unwrap())
        .build()
        .unwrap();
    let mut frames = record(&mut sampler.audio[0], 1);
    messages
        .send(SamplerMessage::SetTrack(Some(track)))
        .unwrap();
    frames.extend(record(&mut sampler.audio[0], 14));
    assert!(frames[..600].iter().all(|&frame| frame == [0.0; 2]));
    assert_eq!(frames[600], [0.25; 2]);
    assert_eq!(frames[601], [0.078125; 2]);
    assert_eq!(frames[604], [0.125; 2]);
    assert_eq!(&frames[600..1200], &frames[1200..1800]);
}

#[test]
fn rejects_invalid_track_configuration_and_selection() {
    let wavs = TestWavs::new();
    let config = wavs.track("test", 1_000, 1, &[0], 0);
    let invalid = |err: io::Error| assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    let with_config = |mut file_config: TestTrackConfig, update: fn(&mut TrackConfig)| {
        update(&mut file_config.config);
        file_config
    };
    for configs in [
        vec![],
        vec![config.clone(), config.clone()],
        vec![with_config(config.clone(), |config| config.bpm = f64::NAN)],
        vec![with_config(config.clone(), |config| {
            config.offset_beats_till_first_bar = 1
        })],
        vec![with_config(config.clone(), |config| {
            config.offset_beats_till_first_bar = i64::MAX
        })],
        vec![with_config(config.clone(), |config| {
            config.offset_frames_till_first_beat = i64::MAX;
            config.offset_beats_till_first_bar = 1;
        })],
    ] {
        invalid(TrackBank::from_test_files(configs).err().unwrap());
    }
    let section = TrackSection {
        name: "Verse".into(),
        bars: 0,
    };
    let mut invalid_sections = config.clone();
    invalid_sections.config.sections = vec![section.clone()];
    invalid(
        TrackBank::from_test_files([invalid_sections])
            .err()
            .unwrap(),
    );
    let bank = TrackBank::from_test_files([config]).unwrap();
    let sampler = Sampler::builder()
        .with_track_bank(bank)
        .with_audio_writer(Writer(1_000))
        .build()
        .unwrap();
    let sender = sampler.sender();
    invalid(
        sender
            .send(SamplerMessage::SetTrack(Some(TrackId(1))))
            .unwrap_err(),
    );
    let sampler = Sampler::builder()
        .with_audio_writer(Writer(1_000))
        .build()
        .unwrap();
    for message in [
        SamplerMessage::SetTrack(None),
        SamplerMessage::SetSectionLoop(true),
        SamplerMessage::JumpToSection(0),
    ] {
        let err = sampler.sender().send(message).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    }
}

#[test]
fn registers_tracks_from_samples_and_rejects_duplicate_ids() {
    let mut sampler = Sampler::builder()
        .with_audio_writer(Writer(1_000))
        .build()
        .unwrap();
    let config = TrackConfig {
        id: "registered".into(),
        bpm: 120.0,
        key: MusicalKey::A,
        offset_frames_till_first_beat: 0,
        offset_beats_till_first_bar: 0,
        sections: Vec::new(),
    };
    let sample = Sample::from_samples(vec![0.25, 0.25]).unwrap();
    let arrangement = TrackConfig::new("arrangement").with_sections([TrackSection {
        name: "Verse".into(),
        bars: 8,
    }]);
    with_render_pump(&mut sampler, |sampler| {
        sampler.register_track(config.clone(), Some(sample.clone()))?;
        sampler.register_track(arrangement, None)?;
        sampler
            .get_controller()
            .set_track(Some("registered".into()))?;
        assert_eq!(
            sampler
                .list_tracks()?
                .iter()
                .map(|config| config.id.as_str())
                .collect::<Vec<_>>(),
            ["registered", "arrangement"]
        );
        assert_eq!(
            sampler
                .register_track(config, Some(sample))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        Ok::<(), io::Error>(())
    })
    .unwrap();
}
