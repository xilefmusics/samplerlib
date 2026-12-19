use super::*;
use std::sync::OnceLock;

mod contract;

const BUFFER_FRAMES: usize = 128;
const BAR: usize = 96_000;
const PULSE: usize = 12_000;
type Frame = [[f32; 2]; 3];
const SONG_ID: Uuid = Uuid::from_u128(1);
const GUIDE: Uuid = Uuid::from_u128(2);

const PICKUP: Uuid = Uuid::from_u128(109);
const TONE_PAD: Uuid = Uuid::from_u128(1);
const SILENT_PAD: Uuid = Uuid::from_u128(2);

fn section_id(index: usize) -> Uuid {
    Uuid::from_u128(10 + index as u128)
}

struct Engine {
    sampler: Sampler<'static>,
    receiver: SamplerEventReceiver,
}

fn store<T: PartialEq + Clone>(pool: &'static [OnceLock<T>], value: T) -> &'static T {
    for slot in pool {
        let item = slot.get_or_init(|| value.clone());
        if item == &value {
            return item;
        }
    }
    panic!("fixture storage exhausted")
}

fn cue_samples(data: Vec<[f32; 2]>) -> &'static [[f32; 2]] {
    static CLIPS: [OnceLock<Vec<[f32; 2]>>; 24] = [const { OnceLock::new() }; 24];
    store(&CLIPS, data)
}

fn fixture(sections: &[(&str, u32)], bars: usize, offset: i64) -> Engine {
    static PCM: OnceLock<Vec<[f32; 2]>> = OnceLock::new();
    let mut sampler = Sampler::new();
    sampler.click_register_hard(&[[1.0, 0.5]]);
    sampler.click_register_soft(&[[0.25, 0.125]]);
    if bars > 0 {
        let samples = PCM.get_or_init(|| {
            (0..8 * BAR)
                .map(|i| {
                    let v = (1 + i / BAR) as f32 / 16.0;
                    [v, -v]
                })
                .collect()
        });
        sampler
            .track_register(Track {
                id: SONG_ID,
                key: Key::A,
                offset_frames_till_first_beat: offset,
                samples: &samples[..bars * BAR],
                ..Default::default()
            })
            .unwrap();
    }
    if !sections.is_empty() {
        static GUIDES: [OnceLock<Vec<GuideSection>>; 8] = [const { OnceLock::new() }; 8];
        let data = sections
            .iter()
            .enumerate()
            .map(|(i, (_, n))| GuideSection {
                id: section_id(i),
                duration_beats: *n as i32 * 4,
                events: Vec::new(),
            })
            .collect::<Vec<_>>();
        sampler
            .guide_register(Guide {
                id: GUIDE,
                track_id: (bars > 0).then_some(SONG_ID),
                sections: store(&GUIDES, data),
            })
            .unwrap();
        for (i, (name, _)) in sections.iter().enumerate() {
            sampler.set_section_name(section_id(i), name).unwrap();
        }
    }
    for (i, name) in [
        "one", "two", "three", "four", "five", "six", "verse", "verse a", "chorus", "pickup",
    ]
    .iter()
    .enumerate()
    {
        let anchor = if *name == "pickup" { 64 } else { 0 };
        let samples = cue_samples(vec![[(i + 1) as f32 / 16.0; 2]; 1 + 2 * anchor]);
        sampler
            .register_named_cue(
                Cue {
                    id: Uuid::from_u128(100 + i as u128),
                    samples,
                },
                name,
                anchor,
            )
            .unwrap();
    }
    let receiver = sampler.listen().unwrap();
    Engine { sampler, receiver }
}

impl Engine {
    fn events(&self) -> Vec<SamplerEvent> {
        use SamplerEvent::*;
        std::iter::from_fn(|| self.receiver.try_recv().ok())
            .map(|timed| timed.event)
            .filter(|event| {
                matches!(
                    event,
                    Playing
                        | Paused
                        | Stopped
                        | SectionChanged { .. }
                        | SectionCleared
                        | SectionJumped { .. }
                        | SectionJumpSkipped { .. }
                        | NextBarApplied { .. }
                        | NextBarSkipped { .. }
                )
            })
            .collect()
    }

    fn render(&mut self, frames: usize) -> Vec<Frame> {
        let mut output = Vec::with_capacity(frames);
        let mut buses = [[[0.0; 2]; BUFFER_FRAMES]; 4];
        let [click, guide, track, pad] = &mut buses;
        for _ in 0..frames / BUFFER_FRAMES {
            self.sampler
                .render(AudioBlock::new(click, guide, track, pad).unwrap());
            output.extend((0..BUFFER_FRAMES).map(|i| [click[i], guide[i], track[i]]));
        }
        assert_eq!(output.len(), frames);
        output
    }

    fn add_cue(&mut self, name: &str, frame: [f32; 2]) {
        self.sampler
            .register_named_cue(
                Cue {
                    id: Uuid::new_v4(),
                    samples: cue_samples(vec![frame]),
                },
                name,
                0,
            )
            .unwrap();
    }
}

fn pad_fixture() -> Sampler<'static> {
    static TONE: OnceLock<Vec<[f32; 2]>> = OnceLock::new();
    let samples = TONE.get_or_init(|| {
        (0..480)
            .map(|i| {
                let v = (i as f32 * std::f32::consts::TAU / 48.0).sin() * 0.05;
                [v, -v]
            })
            .collect()
    });
    let mut sampler = Sampler::new();
    for (id, samples) in [
        (TONE_PAD, samples.as_slice()),
        (SILENT_PAD, &[[0.0; 2]; 480]),
    ] {
        sampler
            .pad_register(Pad {
                id,
                key: Key::Fs,
                samples,
                ..Default::default()
            })
            .unwrap();
    }
    sampler
}

fn pad_frame(sampler: &mut Sampler<'_>) -> StereoFrame {
    let [click, guide, track, pad] = &mut [[[0.0; 2]; 1]; 4];
    sampler.render(AudioBlock::new(click, guide, track, pad).unwrap());
    pad[0]
}
