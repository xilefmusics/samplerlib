use super::{
    AudioSource, Bpm, ClickMode, Cue, CueCountIn, Guide, Key, Meter, Pad, PendingSwitch,
    SamplerController, SamplerError, SamplerEventReceiver, SamplerObserver, StereoFrame, Track,
    Transition, TransportPosition, Uuid,
};

pub trait SamplerControl: AudioSource {
    fn validate_command(&self, _command: super::SamplerCommand) -> Result<(), SamplerError> {
        Ok(())
    }

    fn playback(&mut self, _command: super::PlaybackCommand) -> Result<(), SamplerError> {
        Err(SamplerError::InvalidParameter)
    }

    fn set_bpm(&mut self, bpm: Bpm);
    fn bpm(&self) -> Bpm;
    fn pending_bpm(&self) -> Option<Bpm>;

    fn set_key(&mut self, key: Key);
    fn key(&self) -> Key;
    fn pending_key(&self) -> Option<Key>;

    fn set_meter(&mut self, meter: Meter);
    fn meter(&self) -> Meter;
    fn pending_meter(&self) -> Option<Meter>;
    fn position(&self) -> TransportPosition;
    fn observer(&mut self) -> Option<SamplerObserver>;
    fn schedule_transition(&mut self, transition: Transition) -> Result<(), SamplerError>;
    fn controller(&mut self) -> Option<SamplerController>;
    fn listen(&mut self) -> Option<SamplerEventReceiver>;
}

pub trait ClickSampler<'assets> {
    fn click_register_hard(&mut self, samples: &'assets [StereoFrame]);
    fn click_register_soft(&mut self, samples: &'assets [StereoFrame]);

    fn click_set_active(&mut self, active: bool);
    fn click_active(&self) -> bool;

    fn click_set_mode(&mut self, click_mode: ClickMode);
    fn click_mode(&self) -> ClickMode;

    fn click_set_gain_db(&mut self, gain_db: f32);
    fn click_gain_db(&self) -> f32;
}

pub trait CueSampler<'assets> {
    fn cue_register(&mut self, cue: Cue<'assets>) -> Result<(), SamplerError>;
    fn cue_unregister(&mut self, id: Uuid) -> Result<(), SamplerError>;

    fn cue_list(&self) -> &[Cue<'assets>];
    fn cue_get(&self, id: Uuid) -> Option<&Cue<'assets>>;

    fn cue_set_count_in(&mut self, cue_count_in: CueCountIn<'assets>);
    fn cue_count_in(&self) -> &CueCountIn<'assets>;
}

pub trait TrackSampler<'assets> {
    fn track_register(&mut self, track: Track<'assets>) -> Result<(), SamplerError>;
    fn track_unregister(&mut self, id: Uuid) -> Result<(), SamplerError>;

    fn track_list(&self) -> &[Track<'assets>];
    fn track_get(&self, id: Uuid) -> Option<&Track<'assets>>;

    fn track_switch(&mut self, id: Option<Uuid>) -> Result<(), SamplerError>;
    fn track_pending(&self) -> PendingSwitch;
    fn track_current(&self) -> Option<&Track<'assets>>;

    fn track_set_attack_ms(&mut self, attack: f32);
    fn track_attack_ms(&self) -> f32;

    fn track_set_release_ms(&mut self, release: f32);
    fn track_release_ms(&self) -> f32;

    fn track_set_gain_db(&mut self, gain_db: f32);
    fn track_gain_db(&self) -> f32;
}

pub trait GuideSampler<'assets> {
    fn guide_register(&mut self, guide: Guide<'assets>) -> Result<(), SamplerError>;
    fn guide_unregister(&mut self, id: Uuid) -> Result<(), SamplerError>;

    fn guide_list(&self) -> &[Guide<'assets>];
    fn guide_get(&self, id: Uuid) -> Option<&Guide<'assets>>;

    fn guide_switch(&mut self, id: Option<Uuid>) -> Result<(), SamplerError>;
    fn guide_pending(&self) -> PendingSwitch;
    fn guide_current(&self) -> Option<&Guide<'assets>>;

    fn guide_jump_section(&mut self, id: Uuid) -> Result<(), SamplerError>;
    fn guide_pending_section(&self) -> Option<Uuid>;
    fn guide_current_section(&self) -> Option<Uuid>;

    fn guide_set_loop(&mut self, enabled: bool);
    fn guide_loop(&self) -> bool;

    fn guide_set_gain_db(&mut self, gain_db: f32);
    fn guide_gain_db(&self) -> f32;
}

pub trait PadSampler<'assets> {
    fn pad_register(&mut self, pad: Pad<'assets>) -> Result<(), SamplerError>;
    fn pad_unregister(&mut self, id: Uuid) -> Result<(), SamplerError>;

    fn pad_list(&self) -> &[Pad<'assets>];
    fn pad_get(&self, id: Uuid) -> Option<&Pad<'assets>>;

    fn pad_switch(&mut self, id: Option<Uuid>) -> Result<(), SamplerError>;
    fn pad_pending(&self) -> PendingSwitch;
    fn pad_current(&self) -> Option<&Pad<'assets>>;

    fn pad_set_active(&mut self, active: bool);
    fn pad_active(&self) -> bool;

    fn pad_set_attack_ms(&mut self, attack: f32);
    fn pad_attack_ms(&self) -> f32;

    fn pad_set_release_ms(&mut self, release: f32);
    fn pad_release_ms(&self) -> f32;

    fn pad_set_brightness(&mut self, brightness: f32);
    fn pad_brightness(&self) -> f32;

    fn pad_set_gain_db(&mut self, gain_db: f32);
    fn pad_gain_db(&self) -> f32;
}
