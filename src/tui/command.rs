use super::Arrangement;
use samplerlib::sampler::{
    Bpm, Bus, PlaybackCommand, SamplerCommand, SamplerSnapshot, SectionJump, TrackPhase,
};

pub const HELP: &[(&str, &str)] = &[
    ("jump 3", "Section number or name"),
    ("next / prev", "Move one section"),
    ("loop", "Toggle repeat"),
    ("loop on / off", "Set repeat"),
    ("loop 2", "Jump & repeat"),
    ("pause / play", "Pause or resume"),
    ("bpm 96", "Tempo (20–400)"),
    ("key F#", "Target key"),
    ("count", "Count in next bar"),
    ("interfaces", "List outputs"),
    ("interface 2", "Switch output"),
    ("interface default", "System output"),
    ("interface 2 reset", "Use default mix"),
    ("channels", "Output map"),
    ("route click 3", "Mono output"),
    ("route track 1 2", "Left / right"),
    ("route pad off", "Disconnect"),
    ("route reset", "Default mix"),
    ("mute click", "Mute a bus"),
    ("unmute track", "Unmute a bus"),
    ("vol pad 0.5", "Bus level (0–1)"),
    ("gain pad -6", "Bus gain (dB)"),
    ("pad on / off", "Start / fade"),
    ("pad brightness 0.4", "Tone (0–1)"),
    ("pad attack 500", "Fade in (ms)"),
    ("pad release 500", "Fade out (ms)"),
    ("click on / off", "Metronome"),
    ("click weighted", "Or hard, soft"),
    ("track toggle", "Stop / restart"),
    ("track attack 0", "Fade in (ms)"),
    ("track release 0", "Fade out (ms)"),
    ("guide on / off", "Spoken cues"),
    ("sections", "Show arrangement"),
    ("stop", "End at next bar"),
    ("quit", "Exit immediately"),
];

pub fn parse(
    input: &str,
    guide: Option<&Arrangement>,
    state: &SamplerSnapshot,
) -> Result<SamplerCommand, &'static str> {
    use SamplerCommand::*;
    let input = input.to_lowercase();
    let (verb, arg) = split_arg(&input);
    Ok(match (verb, arg) {
        ("pause", "") => Playback(PlaybackCommand::Pause),
        ("play" | "resume", "") => Playback(PlaybackCommand::Start),
        ("stop", "") => Playback(PlaybackCommand::Stop),
        ("count", "") => Playback(PlaybackCommand::CountIn(None)),
        ("bpm", value) => {
            let bpm = value
                .parse::<f64>()
                .ok()
                .filter(|v| (20.0..=400.0).contains(v))
                .ok_or("Use bpm <20–400>")?;
            SetBpm(Bpm::new(bpm).map_err(|_| "Invalid tempo")?)
        }
        ("key", value) => SetKey(value.parse().map_err(|_| "Use a key like C, F# or Bb")?),
        ("mute" | "unmute", name) => {
            Playback(PlaybackCommand::SetMuted(bus(name)?, verb == "mute"))
        }
        ("vol" | "volume" | "gain", values) => {
            let (name, value) = split_arg(values);
            let bus = bus(name)?;
            if verb != "gain" {
                let level = value
                    .parse::<f32>()
                    .ok()
                    .filter(|v| (0.0..=1.0).contains(v))
                    .ok_or("Use vol <bus> <0–1>")?;
                return Ok(Playback(PlaybackCommand::SetVolume(bus, level)));
            }
            let db = value
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite() || *v == f32::NEG_INFINITY)
                .ok_or("Use gain <bus> <dB>")?;
            match bus {
                Bus::Click => ClickSetGainDb(db),
                Bus::Guide => GuideSetGainDb(db),
                Bus::Track => TrackSetGainDb(db),
                Bus::Pad => PadSetGainDb(db),
            }
        }
        ("click", "on" | "off") => ClickSetActive(arg == "on"),
        ("click", mode) => ClickSetMode(
            mode.strip_prefix("mode ")
                .unwrap_or(mode)
                .parse()
                .map_err(|_| "Use click on/off or hard/soft/weighted")?,
        ),
        ("guide", "on" | "off") => Playback(PlaybackCommand::SetGuideEnabled(arg == "on")),
        ("pad", "on" | "off") => PadSetActive(arg == "on"),
        ("track", "toggle") => Playback(PlaybackCommand::ToggleTrack),
        ("pad" | "track", values) => {
            let (parameter, value) = split_arg(values);
            let value = value
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0)
                .ok_or("Expected a nonnegative number")?;
            match (verb, parameter) {
                ("pad", "brightness") if value <= 1.0 => PadSetBrightness(value),
                ("pad", "brightness") => return Err("Use pad brightness <0–1>"),
                ("pad", "attack") => PadSetAttackMs(value),
                ("pad", "release") => PadSetReleaseMs(value),
                ("track", "attack") => TrackSetAttackMs(value),
                ("track", "release") => TrackSetReleaseMs(value),
                _ => return Err("Unknown parameter. Type help"),
            }
        }
        ("loop" | "looping", "" | "on" | "off") => {
            let guide = guide.ok_or("Guide needs --guide-json")?;
            let looping = match arg {
                "on" => true,
                "off" => false,
                _ => state.loop_section.is_none(),
            };
            if let Some(index) = state
                .pending_section
                .and_then(|id| guide.sections.iter().position(|s| s.id == id))
            {
                Playback(PlaybackCommand::Jump(SectionJump { index, looping }))
            } else {
                GuideSetLoop(looping)
            }
        }
        ("jump" | "loop" | "looping", _) | ("next" | "prev", "") => {
            let guide = guide.ok_or("Guide needs --guide-json")?;
            let len = guide.sections.len();
            let current = state.section.map(|section| section.index);
            let index = match verb {
                "next" => match current {
                    Some(i) if i + 1 < len => i + 1,
                    None if state.phase == Some(TrackPhase::CountIn) => 0,
                    _ => return Err("No next section"),
                },
                "prev" => match current {
                    Some(i) if i > 0 => i - 1,
                    None if matches!(
                        state.phase,
                        Some(TrackPhase::Tail | TrackPhase::Finished)
                    ) =>
                    {
                        len - 1
                    }
                    _ => return Err("No previous section"),
                },
                _ => section_index(guide, arg)?,
            };
            Playback(PlaybackCommand::Jump(SectionJump {
                index,
                looping: matches!(verb, "loop" | "looping"),
            }))
        }
        _ => return Err("Invalid command. Type help"),
    })
}

fn split_arg(input: &str) -> (&str, &str) {
    input
        .split_once(char::is_whitespace)
        .map_or((input, ""), |(name, value)| (name, value.trim()))
}

fn section_index(guide: &Arrangement, target: &str) -> Result<usize, &'static str> {
    if let Ok(number) = target.parse::<usize>() {
        return number
            .checked_sub(1)
            .filter(|&i| i < guide.sections.len())
            .ok_or("Section number out of range");
    }
    let mut matches = guide
        .names
        .iter()
        .enumerate()
        .filter(|(_, name)| name.trim().to_lowercase() == target);
    let (index, _) = matches.next().ok_or("Use a section number or name")?;
    if matches.next().is_some() {
        return Err("Repeated name. Use a number");
    }
    Ok(index)
}

pub fn bus(name: &str) -> Result<Bus, &'static str> {
    match name {
        "click" => Ok(Bus::Click),
        "guide" => Ok(Bus::Guide),
        "track" => Ok(Bus::Track),
        "pad" => Ok(Bus::Pad),
        _ => Err("Bus: click/guide/track/pad"),
    }
}
