use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use clap::{Args as ClapArgs, Parser, Subcommand, ValueEnum};
use samplerlib::algorithms::{
    process_voice_cue, BeatOffsetStreamAnalyzer, BpmStreamAnalyzer, Chord, ChordStreamAnalyzer,
    DetectBeatOffsetConfig, DetectBpmConfig, DetectChordsConfig, DetectDownbeatConfig,
    DetectMusicalKeyConfig, DownbeatStreamAnalyzer, MusicalKeyStreamAnalyzer, PcmSampleSource,
    ProcessVoiceCueConfig,
};
use samplerlib::sample::AudioChunkReader;
use samplerlib::sample::Sample;
use samplerlib::sampler::{
    ClickMode, LoopCrossfade, Meter, MusicalKey, PadConfig, Sampler, SamplerController,
    TrackConfig, TrackSection,
};

const STREAM_CHUNK_SAMPLES: usize = 4_096;
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Parser)]
#[command(
    name = "samplerlib",
    version,
    about = "Run audio algorithms or start sampler playback"
)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(about = "Estimate tempo and tempo changes from an audio file")]
    Bpm {
        #[arg(value_name = "AUDIO_FILE", help = "Input WAV or MP3 audio file")]
        input: PathBuf,
    },
    #[command(about = "Detect beat offset using a supplied tempo")]
    BeatOffset {
        #[arg(value_name = "AUDIO_FILE", help = "Input WAV or MP3 audio file")]
        input: PathBuf,
        #[arg(long, help = "Track tempo in beats per minute")]
        bpm: f64,
    },
    #[command(about = "Detect musical downbeat phase and signed first-bar offset")]
    Downbeat {
        #[arg(value_name = "AUDIO_FILE", help = "Input WAV or MP3 audio file")]
        input: PathBuf,
        #[arg(long, help = "Track tempo in beats per minute")]
        bpm: f64,
        #[arg(
            long,
            value_name = "SAMPLES",
            help = "Beat phase offset in original-rate samples"
        )]
        beat_offset: u32,
        #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u8).range(2..=12), help = "Beats in each musical bar")]
        beats_per_bar: u8,
    },
    #[command(about = "Estimate the musical key of an audio file")]
    MusicalKey {
        #[arg(value_name = "AUDIO_FILE", help = "Input WAV or MP3 audio file")]
        input: PathBuf,
    },
    #[command(about = "Detect beat-synchronous chords from an audio file")]
    Chords(ChordOptions),
    #[command(about = "Process a spoken cue and write a WAV file")]
    ProcessVoiceCue {
        #[arg(value_name = "AUDIO_FILE", help = "Input WAV or MP3 audio file")]
        input: PathBuf,
        #[arg(
            short,
            long,
            value_name = "WAV_FILE",
            help = "Output processed WAV path"
        )]
        output: PathBuf,
        #[arg(
            long,
            value_enum,
            default_value_t = CuePreset::Natural,
            help = "Processing preset"
        )]
        preset: CuePreset,
    },
    #[command(about = "Start sampler playback from optional audio sources")]
    Play(PlayOptions),
}

#[derive(Debug, ClapArgs)]
struct ChordOptions {
    #[arg(value_name = "AUDIO_FILE", help = "Input WAV or MP3 audio file")]
    input: PathBuf,
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=11), help = "Major key pitch class: C=0, C#=1, ..., B=11")]
    key: u8,
    #[arg(long, help = "Tempo in beats per minute")]
    bpm: f64,
    #[arg(
        long,
        alias = "offset",
        value_name = "SAMPLES",
        help = "Beat phase offset in original-rate samples"
    )]
    beat_offset: u32,
    #[arg(
        long,
        allow_hyphen_values = true,
        help = "Known signed offset in beats; overrides automatic alignment"
    )]
    bar_offset: Option<i64>,
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u8).range(2..=12), help = "Beats in each musical bar")]
    beats_per_bar: u8,
    #[arg(
            long,
            value_parser = clap::value_parser!(f32),
            help = "Confidence of the supplied bar offset"
        )]
    bar_offset_confidence: Option<f32>,
    #[arg(
        long,
        help = "Use confident similar passages to refine uncertain chords"
    )]
    repetition_refinement: bool,
}

impl ChordOptions {
    fn downbeat_position(&self, offset: i64) -> u8 {
        offset.rem_euclid(i64::from(self.beats_per_bar)) as u8
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliMeter {
    #[value(name = "4/4")]
    FourFour,
    #[value(name = "6/8")]
    SixEight,
}

impl From<CliMeter> for Meter {
    fn from(meter: CliMeter) -> Self {
        match meter {
            CliMeter::FourFour => Self::FourFourEighths,
            CliMeter::SixEight => Self::SixEight,
        }
    }
}

#[derive(Debug, ClapArgs)]
struct PlayOptions {
    #[arg(
        long,
        value_enum,
        default_value = "4/4",
        help = "Playback meter, with BPM in quarter notes"
    )]
    meter: CliMeter,
    #[arg(
        long,
        value_name = "SAMPLE",
        action = clap::ArgAction::Set,
        help = "Hard click sample"
    )]
    click_hard: Option<PathBuf>,
    #[arg(
        long,
        value_name = "SAMPLE",
        action = clap::ArgAction::Set,
        help = "Soft click sample"
    )]
    click_soft: Option<PathBuf>,
    #[arg(long, value_name = "SAMPLE", help = "Pad sample to loop")]
    pad: Option<PathBuf>,
    #[arg(long, value_enum, help = "Root key of the pad sample")]
    pad_key: Option<CliKey>,
    #[arg(long, value_name = "AUDIO_FILE", help = "Backing track WAV or MP3")]
    track: Option<PathBuf>,
    #[arg(
        long,
        value_name = "JSON_FILE",
        help = "Guide ID and section arrangement JSON"
    )]
    guide_json: Option<PathBuf>,
    #[arg(long, value_name = "CUEBANK_FILE", help = "Spoken guide cue bank")]
    cuebank: Option<PathBuf>,
    #[arg(
        long,
        default_value_t = 120.0,
        help = "Sampler tempo in beats per minute"
    )]
    bpm: f64,
    #[arg(long, value_enum, help = "Target key for the pad or track")]
    key: Option<CliKey>,
    #[arg(long, help = "Track source tempo in beats per minute")]
    track_bpm: Option<f64>,
    #[arg(long, value_enum, help = "Track source key")]
    track_key: Option<CliKey>,
    #[arg(
        long,
        value_name = "FRAMES",
        help = "Signed frame offset from the first beat in the track"
    )]
    track_offset_frames_till_first_beat: Option<i64>,
    #[arg(
        long,
        value_name = "BEATS",
        help = "Signed whole-beat offset from the first bar in the track"
    )]
    track_offset_beats_till_first_bar: Option<i64>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum CliKey {
    C,
    #[value(alias = "db", alias = "c#")]
    CSharp,
    D,
    #[value(alias = "eb", alias = "d#")]
    DSharp,
    E,
    F,
    #[value(alias = "gb", alias = "f#")]
    FSharp,
    G,
    #[value(alias = "ab", alias = "g#")]
    GSharp,
    A,
    #[value(alias = "bb", alias = "a#")]
    ASharp,
    B,
}

impl From<CliKey> for MusicalKey {
    fn from(key: CliKey) -> Self {
        match key {
            CliKey::C => Self::C,
            CliKey::CSharp => Self::CSharp,
            CliKey::D => Self::D,
            CliKey::DSharp => Self::DSharp,
            CliKey::E => Self::E,
            CliKey::F => Self::F,
            CliKey::FSharp => Self::FSharp,
            CliKey::G => Self::G,
            CliKey::GSharp => Self::GSharp,
            CliKey::A => Self::A,
            CliKey::ASharp => Self::ASharp,
            CliKey::B => Self::B,
        }
    }
}

#[derive(Debug, serde::Deserialize)]
struct GuideJson {
    id: String,
    sections: Vec<GuideSectionJson>,
}

#[derive(Debug, serde::Deserialize)]
struct GuideSectionJson {
    name: String,
    bars: u32,
}

impl From<GuideJson> for TrackConfig {
    fn from(guide: GuideJson) -> Self {
        Self::new(guide.id).with_sections(guide.sections.into_iter().map(|section| TrackSection {
            name: section.name,
            bars: section.bars,
        }))
    }
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum CuePreset {
    #[default]
    Natural,
    Tight,
    Hard,
}

fn main() -> Result<(), Box<dyn Error>> {
    match Args::parse().command {
        Command::Bpm { input } => run_bpm(&input),
        Command::BeatOffset { input, bpm } => run_beat_offset(&input, bpm),
        Command::Downbeat {
            input,
            bpm,
            beat_offset,
            beats_per_bar,
        } => run_downbeat(&input, bpm, beat_offset, beats_per_bar),
        Command::MusicalKey { input } => run_musical_key(&input),
        Command::Chords(options) => run_chords(options),
        Command::ProcessVoiceCue {
            input,
            output,
            preset,
        } => run_process_voice_cue(&input, &output, preset),
        Command::Play(options) => run_play(options),
    }
}

fn run_play(options: PlayOptions) -> Result<(), Box<dyn Error>> {
    let mut sampler = Sampler::new().map_err(|error| io::Error::other(error.to_string()))?;
    let events = sampler
        .listen()
        .ok_or_else(|| io::Error::other("sampler event receiver is unavailable"))?;
    let controller = sampler.get_controller();

    // click
    if let Some(path) = options.click_hard.as_deref() {
        sampler.register_click_hard(load_sample(path)?)?;
    }
    if let Some(path) = options.click_soft.as_deref() {
        sampler.register_click_soft(load_sample(path)?)?;
    }
    controller.set_click_volume(1.0)?;
    controller.set_click_mode(ClickMode::Weighted)?;

    // cue
    if let Some(path) = options.cuebank.as_deref() {
        sampler.register_cue_bank(samplerlib::cuebank::CueBank::load_from_file(path, 48_000)?)?;
    }

    println!("loaded cues:");
    for cue in sampler.list_cues()? {
        println!("- {0}", cue.id)
    }

    // track + guide
    let arrangement = options
        .guide_json
        .as_deref()
        .map(load_guide_json)
        .transpose()?;
    let guide_sections = arrangement
        .as_ref()
        .map(|config| {
            config
                .sections
                .iter()
                .map(|section| section.name.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let sample = options.track.as_deref().map(load_sample).transpose()?;
    if sample.is_some() || arrangement.is_some() {
        let config = match (arrangement, options.track.as_deref()) {
            (Some(mut config), Some(_)) => {
                config.id = "audio".to_string();
                config.bpm = options.track_bpm.ok_or("No track bpm")?;
                config.key = options
                    .track_key
                    .map(MusicalKey::from)
                    .ok_or("No track key")?;
                config.offset_frames_till_first_beat = options
                    .track_offset_frames_till_first_beat
                    .ok_or("No track_offset_frames_till_first_beat")?;
                config.offset_beats_till_first_bar = options
                    .track_offset_beats_till_first_bar
                    .ok_or("No track_offset_beats_till_first_bar")?;
                config
            }
            (Some(config), None) => config,
            (None, Some(path)) => TrackConfig::new(
                path.file_name()
                    .and_then(|s| s.to_str())
                    .ok_or("No filename")?,
            )
            .with_bpm(options.track_bpm.ok_or("No track bpm")?)
            .with_key(
                options
                    .track_key
                    .map(MusicalKey::from)
                    .ok_or("No track key")?,
            )
            .with_offset(
                options
                    .track_offset_frames_till_first_beat
                    .ok_or("No track_offset_frames_till_first_beat")?,
                options
                    .track_offset_beats_till_first_bar
                    .ok_or("No track_offset_beats_till_first_bar")?,
            ),
            (None, None) => unreachable!(),
        };
        sampler.register_track(config, sample)?;
    }

    println!("loaded tracks:");
    for track in sampler.list_tracks()? {
        println!("- {0}", track.id);
        controller.set_track(Some(track.id))?;
        controller.set_track_volume(0.8)?;
        controller.set_guide_volume(0.8)?;
    }

    // pad
    if let Some(path) = options.pad.as_deref() {
        let sample = load_sample(path)?;
        sampler.register_pad(
            PadConfig {
                id: "warm".to_string(),
                key: options.pad_key.map(MusicalKey::from).ok_or("No pad key")?,
                loop_crossfade_frames: 49965,
                crossfade: LoopCrossfade::EqualPower,
                gain_db: 7.0,
            },
            sample,
        )?;
    }

    println!("loaded pads:");
    for pad in sampler.list_pads()? {
        println!("- {0}", pad.id);
        controller.set_pad(Some(pad.id))?;
        controller.start_pad()?;
        controller.set_pad_volume(0.2)?;
        controller.set_pad_brightness(0.4)?;
        controller.set_pad_attack(5000.0)?;
        controller.set_pad_release(5000.0)?;
    }

    controller.set_bpm(options.bpm)?;

    if let Some(key) = options.key.map(MusicalKey::from) {
        controller.set_key(key)?;
    }

    controller.set_meter(options.meter.into())?;
    controller.start()?;

    println!("audio devices:");
    for (idx, device) in sampler.list_audio_devices()?.iter().enumerate() {
        println!("- {0}", device.name());
        controller.set_click_writer(idx)?;
        controller.set_pad_writer(idx)?;
        controller.set_guide_writer(idx)?;
        controller.set_track_writer(idx)?;
    }

    print_playback_status(&controller)?;
    if guide_sections.is_empty() {
        for event in events {
            eprintln!("sampler event: {event:?}");
        }
    } else {
        println!("Guide sections:");
        for (index, section) in guide_sections.iter().enumerate() {
            println!("{}. {section}", index + 1);
        }
        println!("Enter a section number to jump or l to loop the current section.");
        println!("Press Ctrl-D to stop.");
        let _event_listener = std::thread::spawn(move || {
            for event in events {
                eprintln!("sampler event: {event:?}");
            }
        });
        loop {
            print!("Section number or l: ");
            io::stdout().flush()?;
            let mut input = String::new();
            if io::stdin().read_line(&mut input)? == 0 {
                break;
            }
            match parse_section_command(&input, guide_sections.len()) {
                Some(SectionCommand::Jump(index)) => {
                    controller.jump_to_section(index)?;
                    println!(
                        "Jump queued to section {}: {}",
                        index + 1,
                        guide_sections[index]
                    );
                }
                Some(SectionCommand::Loop) => {
                    controller.loop_current_section()?;
                    println!("Loop queued for the current section.");
                }
                None => eprintln!(
                    "Enter a number from 1 to {}, or l to loop.",
                    guide_sections.len()
                ),
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SectionCommand {
    Jump(usize),
    Loop,
}

fn parse_section_command(input: &str, section_count: usize) -> Option<SectionCommand> {
    if input.trim().eq_ignore_ascii_case("l") {
        Some(SectionCommand::Loop)
    } else {
        parse_section_number(input, section_count).map(SectionCommand::Jump)
    }
}

fn parse_section_number(input: &str, section_count: usize) -> Option<usize> {
    input
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|number| (1..=section_count).contains(number))
        .map(|number| number - 1)
}

fn print_playback_status(controller: &SamplerController) -> io::Result<()> {
    println!(
        "pad(attack={0:?}, release={1:?}, brightness={2:?}, volume={3:?}, playing={4:?})",
        controller.pad_attack()?,
        controller.pad_release()?,
        controller.pad_brightness()?,
        controller.pad_volume()?,
        controller.pad_playing()?
    );
    println!(
        "guide(volume={0:?}, enabled={1:?})",
        controller.guide_volume()?,
        controller.guide_enabled()?
    );
    println!(
        "click(volume={0:?}, mode={1:?})",
        controller.click_volume()?,
        controller.click_mode()?
    );
    println!(
        "track(volume={0:?}, count={1:?}, toggle_pending={2:?})",
        controller.track_volume()?,
        controller.track_count()?,
        controller.track_toggle_pending()?
    );
    println!(
        "general(bpm={0:?}, key={1:?}, meter={2:?})",
        controller.bpm()?,
        controller.key()?,
        controller.meter()?
    );

    Ok(())
}

fn load_sample(path: &Path) -> io::Result<Sample> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    if extension.eq_ignore_ascii_case("wav") {
        Ok(Sample::load_from_wave(path)?)
    } else if extension.eq_ignore_ascii_case("mp3") {
        Ok(Sample::load_from_mp3(path)?)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{}: expected a WAV or MP3 file", path.display()),
        ))
    }
}

fn load_guide_json(path: &Path) -> io::Result<TrackConfig> {
    let bytes = fs::read(path)?;
    let guide = serde_json::from_slice::<GuideJson>(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(guide.into())
}

fn run_bpm(path: &Path) -> Result<(), Box<dyn Error>> {
    let mut analyzer = None;
    let (sample_rate, _) = decode_mono_chunks(path, |rate, chunk| {
        if analyzer.is_none() {
            analyzer = Some(BpmStreamAnalyzer::new(rate, &DetectBpmConfig::default())?);
        }
        analyzer
            .as_mut()
            .ok_or_else(|| io::Error::other("BPM analyzer was not initialized"))?
            .process_chunk(chunk)?;
        Ok(())
    })?;
    let result = analyzer
        .ok_or_else(|| io::Error::other("BPM analyzer was not initialized"))?
        .finalize()?;
    println!("BPM: {:.2}", result.bpm);
    println!("Confidence: {:.3}", result.confidence);
    println!("Metrical confidence: {:.3}", result.metrical_confidence);
    println!("Tempo stability: {:.3}", result.tempo_stability);
    println!("Constant tempo: {}", result.is_constant_tempo);
    if let Some(uncertainty) = result.bpm_uncertainty {
        println!("BPM uncertainty: ±{uncertainty:.2}");
    }
    for candidate in result.candidates {
        println!(
            "Candidate: {:.2} BPM (score {:.3})",
            candidate.bpm, candidate.score
        );
    }
    for segment in result.tempo_segments {
        println!(
            "Tempo segment: {:.2}s–{:.2}s at {:.2} BPM (confidence {:.3})",
            segment.start_sample as f64 / f64::from(sample_rate),
            segment.end_sample as f64 / f64::from(sample_rate),
            segment.bpm,
            segment.confidence
        );
    }
    Ok(())
}

fn run_beat_offset(path: &Path, bpm: f64) -> Result<(), Box<dyn Error>> {
    let mut analyzer = None;
    let mut pcm = PcmSpool::create()?;
    let (sample_rate, _) = decode_mono_chunks(path, |rate, chunk| {
        if analyzer.is_none() {
            analyzer = Some(BeatOffsetStreamAnalyzer::new(
                rate,
                bpm,
                &DetectBeatOffsetConfig::default(),
            )?);
        }
        analyzer
            .as_mut()
            .ok_or_else(|| io::Error::other("beat offset analyzer was not initialized"))?
            .process_chunk(chunk)?;
        pcm.write_samples(chunk)?;
        Ok(())
    })?;
    let result = analyzer
        .ok_or_else(|| io::Error::other("beat offset analyzer was not initialized"))?
        .finalize(&mut pcm)?;
    if let Some(offset) = result.offset {
        println!(
            "Beat offset: {offset} samples ({:.2} ms)",
            f64::from(offset) * 1_000.0 / f64::from(sample_rate)
        );
    } else {
        println!("Beat offset: not detected");
    }
    if let Some(confidence) = result.confidence {
        println!("Confidence: {confidence:.3}");
    }
    if let Some(estimated_bpm) = result.estimated_bpm {
        println!("Estimated BPM: {estimated_bpm:.2}");
    }
    if let Some(deviation) = result.tempo_deviation_bpm {
        println!("Tempo deviation: {deviation:+.3} BPM");
    }
    if let Some(alternative) = result.alternative_offset {
        println!("Alternative offset: {alternative} samples");
    }
    Ok(())
}

fn run_downbeat(
    path: &Path,
    bpm: f64,
    beat_offset: u32,
    beats_per_bar: u8,
) -> Result<(), Box<dyn Error>> {
    let config = DetectDownbeatConfig {
        beats_per_bar,
        ..DetectDownbeatConfig::default()
    };
    let mut analyzer: Option<DownbeatStreamAnalyzer> = None;
    decode_mono_chunks(path, |rate, chunk| {
        if analyzer.is_none() {
            analyzer = Some(DownbeatStreamAnalyzer::new(
                rate,
                bpm,
                beat_offset,
                &config,
            )?);
        }
        analyzer
            .as_mut()
            .ok_or_else(|| io::Error::other("downbeat analyzer was not initialized"))?
            .process_chunk(chunk)?;
        Ok(())
    })?;
    let result = analyzer
        .ok_or_else(|| io::Error::other("downbeat analyzer was not initialized"))?
        .finalize()?;
    println!(
        "Offset beats till first bar: {}",
        result.offset_beats_till_first_bar
    );
    println!("Confidence: {:.3}", result.confidence);
    println!("Bar phase confidence: {:.3}", result.bar_phase_confidence);
    println!("Bar origin confidence: {:.3}", result.bar_origin_confidence);
    println!("Candidate probability: {:.3}", result.candidate_probability);
    if let Some(alternative) = result.alternative_offset_beats_till_first_bar {
        println!("Alternative offset: {alternative}");
        println!(
            "Alternative confidence: {:.3}",
            result.alternative_confidence.unwrap_or(0.0)
        );
        println!(
            "Alternative candidate probability: {:.3}",
            result.alternative_candidate_probability.unwrap_or(0.0)
        );
    } else {
        println!("Alternative offset: --");
        println!("Alternative confidence: --");
        println!("Alternative candidate probability: --");
    }
    if let Some(opposite_sign) = result.opposite_sign_offset_beats_till_first_bar {
        println!("Opposite-sign offset: {opposite_sign}");
        println!(
            "Opposite-sign candidate probability: {:.3}",
            result.opposite_sign_candidate_probability.unwrap_or(0.0)
        );
    } else {
        println!("Opposite-sign offset: --");
        println!("Opposite-sign candidate probability: --");
    }
    Ok(())
}

fn run_musical_key(path: &Path) -> Result<(), Box<dyn Error>> {
    let mut analyzer = None;
    let (sample_rate, _) = decode_mono_chunks(path, |rate, chunk| {
        if analyzer.is_none() {
            analyzer = Some(MusicalKeyStreamAnalyzer::new(
                rate,
                &DetectMusicalKeyConfig::default(),
            )?);
        }
        analyzer
            .as_mut()
            .ok_or_else(|| io::Error::other("key analyzer was not initialized"))?
            .process_chunk(chunk)?;
        Ok(())
    })?;
    let result = analyzer
        .ok_or_else(|| io::Error::other("key analyzer was not initialized"))?
        .finalize()?;
    if let Some(key) = result.key {
        println!("Key: {key}");
    } else {
        println!("Key: not detected");
    }
    if let Some(confidence) = result.confidence {
        println!("Confidence: {confidence:.3}");
    }
    if let Some(alternative) = result.alternative_key {
        println!("Alternative key: {alternative}");
    }
    for candidate in result.candidates {
        println!(
            "Candidate: {} (score {:.3})",
            candidate.key, candidate.score
        );
    }
    for segment in result.key_segments {
        println!(
            "Key segment: {:.2}s–{:.2}s in {} (confidence {:.3})",
            segment.start_sample as f64 / f64::from(sample_rate),
            segment.end_sample as f64 / f64::from(sample_rate),
            segment.key,
            segment.confidence
        );
    }
    Ok(())
}

fn run_chords(options: ChordOptions) -> Result<(), Box<dyn Error>> {
    let ChordOptions {
        input: ref audio_path,
        key,
        bpm,
        beat_offset,
        beats_per_bar,
        bar_offset,
        bar_offset_confidence,
        repetition_refinement,
    } = options;
    let (bar_offset, alignment_source, downbeat_prior_strength) = if let Some(offset) = bar_offset {
        let confidence = bar_offset_confidence.unwrap_or(1.0);
        if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
            return Err(io::Error::other("bar offset confidence must be between 0 and 1").into());
        }
        (offset, "explicit", confidence)
    } else {
        if bar_offset_confidence.is_some() {
            return Err(io::Error::other("bar offset confidence requires --bar-offset").into());
        }
        let alignment = detect_downbeat_from_path(audio_path, bpm, beat_offset, beats_per_bar)?;
        (
            alignment.offset_beats_till_first_bar,
            "automatic",
            alignment.bar_phase_confidence,
        )
    };
    let downbeat_position = options.downbeat_position(bar_offset);
    let mut analyzer: Option<ChordStreamAnalyzer> = None;
    let (sample_rate, sample_count) = decode_mono_chunks(audio_path, |rate, chunk| {
        if analyzer.is_none() {
            analyzer = Some(ChordStreamAnalyzer::new(
                rate,
                bpm,
                beat_offset,
                key,
                &DetectChordsConfig {
                    beats_per_bar,
                    downbeat_position,
                    downbeat_prior_strength,
                    repetition_refinement,
                    ..DetectChordsConfig::default()
                },
            )?);
        }
        analyzer
            .as_mut()
            .ok_or_else(|| io::Error::other("chord analyzer was not initialized"))?
            .process_chunk(chunk)?;
        Ok(())
    })?;
    let result = analyzer
        .ok_or_else(|| io::Error::other("chord analyzer was not initialized"))?
        .finalize()?;
    println!("Analyzed {sample_count} samples at {sample_rate} Hz");
    println!("Key pitch class: {key}");
    println!("Tempo: {bpm:.2} BPM; beat offset: {beat_offset} samples");
    println!("Downbeat offset: {bar_offset} beats ({alignment_source})");
    println!("Overall confidence: {:.3}", result.confidence);
    if let Some(stats) = result.repetition_refinement {
        println!(
            "Repetition refinement: {} eligible source passages ({} beats), {} targets received evidence, {} chord labels changed",
            stats.eligible_source_passages,
            stats.eligible_source_beats,
            stats.supported_target_beats,
            stats.changed_labels
        );
    }
    for beat in result.beats {
        let label = beat
            .chord
            .map(format_chord)
            .unwrap_or_else(|| format!("{:?}", beat.observation));
        println!(
            "Beat {} [{}..{}): {} (confidence {:.3}, acoustic {:.3}, observation {:?}, changed {})",
            beat.beat_index,
            beat.start_sample,
            beat.end_sample,
            label,
            beat.confidence,
            beat.acoustic_confidence,
            beat.observation,
            beat.is_chord_change
        );
    }
    Ok(())
}

fn detect_downbeat_from_path(
    path: &Path,
    bpm: f64,
    beat_offset: u32,
    beats_per_bar: u8,
) -> Result<samplerlib::algorithms::DetectDownbeatResult, Box<dyn Error>> {
    let config = DetectDownbeatConfig {
        beats_per_bar,
        ..DetectDownbeatConfig::default()
    };
    let mut analyzer: Option<DownbeatStreamAnalyzer> = None;
    decode_mono_chunks(path, |rate, chunk| {
        if analyzer.is_none() {
            analyzer = Some(DownbeatStreamAnalyzer::new(
                rate,
                bpm,
                beat_offset,
                &config,
            )?);
        }
        analyzer
            .as_mut()
            .ok_or_else(|| io::Error::other("downbeat analyzer was not initialized"))?
            .process_chunk(chunk)?;
        Ok(())
    })?;
    analyzer
        .ok_or_else(|| io::Error::other("downbeat analyzer was not initialized"))?
        .finalize()
        .map_err(Into::into)
}

fn format_chord(chord: Chord) -> String {
    chord.to_string()
}

fn run_process_voice_cue(
    input: &Path,
    output: &Path,
    preset: CuePreset,
) -> Result<(), Box<dyn Error>> {
    let bytes = fs::read(input)?;
    let config = match preset {
        CuePreset::Natural => ProcessVoiceCueConfig::natural(),
        CuePreset::Tight => ProcessVoiceCueConfig::tight(),
        CuePreset::Hard => ProcessVoiceCueConfig::hard(),
    };
    let result = process_voice_cue(&bytes, &config)?;
    fs::write(output, &result.bytes)?;
    println!("Wrote {}", output.display());
    println!(
        "Duration: {:.1} ms → {:.1} ms",
        result.original_duration_ms, result.processed_duration_ms
    );
    println!(
        "Anchor: {:.1} ms → {:.1} ms (verified {:.1} ms; confidence {:.3})",
        result.original_anchor_ms,
        result.processed_anchor_ms,
        result.verified_anchor_ms,
        result.anchor_confidence
    );
    println!(
        "Peak: {:.1} dBFS; RMS: {:.1} dBFS",
        result.peak_db, result.rms_db
    );
    if result.needs_review {
        println!("Review recommended: {}", result.review_reasons.join(", "));
    }
    Ok(())
}

fn decode_mono_chunks(
    path: &Path,
    mut process_chunk: impl FnMut(u32, &[f32]) -> Result<(), Box<dyn Error>>,
) -> Result<(u32, usize), Box<dyn Error>> {
    let mut reader = AudioChunkReader::open(path)?;
    let sample_rate = reader.sample_rate();
    let channels = usize::from(reader.channels());
    let mut sample_count = 0usize;
    let mut mono_chunk = Vec::new();

    while let Some(interleaved) = reader.read_chunk()? {
        let frame_count = interleaved.len() / channels;
        mono_chunk.clear();
        mono_chunk
            .try_reserve(frame_count)
            .map_err(|_| io::Error::other("could not allocate decoded audio chunk"))?;
        for frame in interleaved.chunks_exact(channels) {
            let sum = frame.iter().copied().sum::<f32>();
            mono_chunk.push((sum / channels as f32).clamp(-1.0, 1.0));
        }
        for chunk in mono_chunk.chunks(STREAM_CHUNK_SAMPLES) {
            process_chunk(sample_rate, chunk)?;
        }
        sample_count = sample_count
            .checked_add(mono_chunk.len())
            .ok_or_else(|| io::Error::other("decoded sample count overflowed"))?;
    }

    if sample_count == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "audio contains no samples").into());
    }
    Ok((sample_rate, sample_count))
}

struct PcmSpool {
    path: PathBuf,
    writer: Option<BufWriter<File>>,
    reader: Option<File>,
    sample_count: usize,
    byte_buffer: Vec<u8>,
}

impl PcmSpool {
    fn create() -> io::Result<Self> {
        let mut byte_buffer = Vec::new();
        byte_buffer
            .try_reserve_exact(STREAM_CHUNK_SAMPLES * 4)
            .map_err(|_| io::Error::other("could not allocate PCM spool buffer"))?;
        for _ in 0..100 {
            let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "samplerlib-cli-pcm-{}-{sequence}.f32",
                std::process::id()
            ));
            let mut options = OpenOptions::new();
            options.read(true).write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        writer: Some(BufWriter::new(file)),
                        reader: None,
                        sample_count: 0,
                        byte_buffer,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a temporary PCM file",
        ))
    }

    fn write_samples(&mut self, samples: &[f32]) -> io::Result<()> {
        let sample_count = self
            .sample_count
            .checked_add(samples.len())
            .ok_or_else(|| io::Error::other("PCM sample count overflowed"))?;
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| io::Error::other("PCM spool is already finalized"))?;
        for chunk in samples.chunks(STREAM_CHUNK_SAMPLES) {
            self.byte_buffer.clear();
            for sample in chunk {
                self.byte_buffer.extend_from_slice(&sample.to_le_bytes());
            }
            writer.write_all(&self.byte_buffer)?;
        }
        self.sample_count = sample_count;
        Ok(())
    }

    fn prepare_reader(&mut self) -> io::Result<()> {
        if self.reader.is_none() {
            let mut writer = self
                .writer
                .take()
                .ok_or_else(|| io::Error::other("PCM spool writer is unavailable"))?;
            writer.flush()?;
            drop(writer);
            self.reader = Some(File::open(&self.path)?);
        }
        Ok(())
    }
}

impl PcmSampleSource for PcmSpool {
    fn read_samples(&mut self, offset: u64, destination: &mut [f32]) -> io::Result<usize> {
        let start = usize::try_from(offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "PCM offset is too large"))?;
        if start >= self.sample_count || destination.is_empty() {
            return Ok(0);
        }
        let count = destination.len().min(self.sample_count - start);
        let byte_count = count
            .checked_mul(4)
            .ok_or_else(|| io::Error::other("PCM read size overflowed"))?;
        let byte_offset = offset
            .checked_mul(4)
            .ok_or_else(|| io::Error::other("PCM file offset overflowed"))?;
        self.prepare_reader()?;
        self.reader
            .as_mut()
            .ok_or_else(|| io::Error::other("PCM spool reader is unavailable"))?
            .seek(SeekFrom::Start(byte_offset))?;
        self.byte_buffer.resize(byte_count, 0);
        self.reader
            .as_mut()
            .ok_or_else(|| io::Error::other("PCM spool reader is unavailable"))?
            .read_exact(&mut self.byte_buffer)?;
        let (words, _) = self.byte_buffer.as_chunks::<4>();
        for (sample, bytes) in destination[..count].iter_mut().zip(words) {
            *sample = f32::from_le_bytes(*bytes);
        }
        Ok(count)
    }
}

impl Drop for PcmSpool {
    fn drop(&mut self) {
        drop(self.writer.take());
        drop(self.reader.take());
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_meter_defaults_and_six_eight_alignment() {
        for (flags, meter) in [
            (vec![], Meter::FourFourEighths),
            (vec!["--meter", "6/8"], Meter::SixEight),
        ] {
            let Command::Play(options) =
                Args::parse_from(["samplerlib", "play"].into_iter().chain(flags)).command
            else {
                panic!()
            };
            assert_eq!(Meter::from(options.meter), meter);
        }
        let args = [
            "samplerlib",
            "chords",
            "song.mp3",
            "--key",
            "10",
            "--bpm",
            "137",
            "--beat-offset",
            "16850",
        ];
        let Command::Chords(defaults) = Args::parse_from(args).command else {
            panic!()
        };
        assert_eq!(defaults.beats_per_bar, 4);
        let Command::Chords(options) =
            Args::parse_from(args.into_iter().chain(["--beats-per-bar", "6"])).command
        else {
            panic!()
        };
        assert_eq!(options.downbeat_position(-3), 3);
        assert_eq!(options.downbeat_position(9), 3);
        assert!(Args::try_parse_from(args.into_iter().chain(["--beats-per-bar", "0"])).is_err());
    }

    #[test]
    fn guide_json_maps_to_a_track_arrangement_with_named_sections() {
        let guide = serde_json::from_str::<GuideJson>(
            r#"{"id":"song","sections":[{"name":"Verse","bars":8}]}"#,
        )
        .unwrap();
        let config = TrackConfig::from(guide);
        assert_eq!(config.id, "song");
        assert_eq!(
            config.sections,
            vec![TrackSection {
                name: "Verse".into(),
                bars: 8,
            }]
        );
    }

    #[test]
    fn section_input_maps_numbers_and_loop_command() {
        assert_eq!(parse_section_command("1", 3), Some(SectionCommand::Jump(0)));
        assert_eq!(
            parse_section_command(" 3\n", 3),
            Some(SectionCommand::Jump(2))
        );
        assert_eq!(parse_section_command("l", 3), Some(SectionCommand::Loop));
        assert_eq!(parse_section_command("L", 3), Some(SectionCommand::Loop));
        assert_eq!(parse_section_command("0", 3), None);
        assert_eq!(parse_section_command("4", 3), None);
        assert_eq!(parse_section_command("verse", 3), None);
    }

    #[test]
    fn cli_keys_map_to_sampler_keys() {
        assert_eq!(MusicalKey::from(CliKey::C), MusicalKey::C);
        assert_eq!(MusicalKey::from(CliKey::FSharp), MusicalKey::FSharp);
        assert_eq!(MusicalKey::from(CliKey::ASharp), MusicalKey::ASharp);
    }

    #[test]
    fn wav_decode_feeds_bounded_mono_chunks() {
        let sample_rate = 8_000u32;
        let frame_count = 6_000usize;
        let data_len = u32::try_from(frame_count * 4).unwrap();
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for index in 0..frame_count {
            let left = (index as i16).wrapping_mul(13);
            let right = (index as i16).wrapping_mul(-7);
            bytes.extend_from_slice(&left.to_le_bytes());
            bytes.extend_from_slice(&right.to_le_bytes());
        }
        let path = std::env::temp_dir().join(format!(
            "samplerlib-cli-test-{}-{}.wav",
            std::process::id(),
            TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, bytes).unwrap();
        let mut decoded = Vec::new();
        let mut chunk_count = 0usize;
        let (actual_rate, actual_count) = decode_mono_chunks(&path, |rate, chunk| {
            assert_eq!(rate, sample_rate);
            assert!(chunk.len() <= STREAM_CHUNK_SAMPLES);
            chunk_count += 1;
            decoded.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(actual_rate, sample_rate);
        assert_eq!(actual_count, frame_count);
        assert_eq!(decoded.len(), frame_count);
        assert!(chunk_count > 1);
        for (index, actual) in decoded.iter().enumerate() {
            let left = (index as i16).wrapping_mul(13);
            let right = (index as i16).wrapping_mul(-7);
            let expected = (f32::from(left) / 32_768.0 + f32::from(right) / 32_768.0) / 2.0;
            assert!((*actual - expected).abs() <= 1.0 / 32_768.0);
        }
    }

    #[test]
    fn pcm_spool_provides_random_access_and_removes_its_file() {
        let mut spool = PcmSpool::create().unwrap();
        let path = spool.path.clone();
        spool
            .write_samples(&[0.125, -0.5, 0.75, 0.0, 0.25])
            .unwrap();
        let mut samples = [0.0; 3];
        assert_eq!(spool.read_samples(1, &mut samples).unwrap(), 3);
        assert_eq!(samples, [-0.5, 0.75, 0.0]);
        let mut tail = [0.0; 4];
        assert_eq!(spool.read_samples(3, &mut tail).unwrap(), 2);
        assert_eq!(&tail[..2], &[0.0, 0.25]);
        drop(spool);
        assert!(!path.exists());
    }
}
