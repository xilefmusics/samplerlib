# Sampler playback contract

A guide contains the ordered sections and spoken cues of an arrangement.
It can run alone or start a linked backing track. Disabling speech keeps
the arrangement moving. Clearing the guide stops its linked track.

## Running the scenarios

```sh
cargo test --lib sampler::business_logic
cargo test --lib sampler::engine::dsp
cargo test --test sampler
cargo test --no-default-features --features sampler --test playback
cargo test --test router
```

The [playback scenarios](../../src/sampler/business_logic/contract.rs) use a
[fixture](../../src/sampler/business_logic.rs) that registers assets directly
with `Sampler`. Use the test names below as filters, for example
`cargo test --lib late_loop_targets`. The [usage guide](../guide.md#control-playback)
describes the controls and both timing modes.

- The fixture uses 48,000 stereo frames/s, 128 frames per render block, 120 BPM and 4/4.
  Index zero is the first frame. Rendering exactly a bar stops **before** the next downbeat.
  Send a boundary command before rendering that downbeat. The fixture drives the renderer
  directly while playing.
- `fixture(sections, audio_bars, offset_frames)` supplies one song. Zero audio bars means
  guide only. Bar N of the source is constant stereo `[N/16, -N/16]`, starting at N = 1.
  Read click, guide and backing from buses 0, 1 and 2. A jump to source bar 4 must
  actually reach `[0.25, -0.25]`, even if the UI already shows the right section.
- Hard and soft clicks are single stereo impulses `[1, 0.5]` and `[0.25, 0.125]`.
  One through six, verse, verse A, chorus and pickup have levels 1 through 10 divided by 16.
  Pickup lasts 129 frames with anchor 64. The pad fixture loops a 1 kHz opposite-polarity
  stereo tone or silence. Measure level over complete cycles so phase cannot fake a fade.

## Linked guide and track

| User action or condition | Observable result | Test filter |
|---|---|---|
| IF a guide has linked backing and the arrangement is selected | THEN start both on the same downbeat, using one lead-in and one section cursor. The first section starts after the count. | `linked_guide_announces` |
| IF the arrangement has sections and no audio | THEN run counts, jumps and section changes normally with a silent backing bus. After the last section the sampler reports Tail. | `missing_selection_reports`, `one_bar_sections` |
| IF backing has no sections and the guide is enabled | THEN generate a plain opening count. IF the guide is muted and no manual count is due THEN play immediately at selection. | `toggle_parity` |
| WHEN the user stops the guide | THEN mute speech, keep the arrangement moving, and retain the opening lead-in for sectioned songs. Starting the guide unmutes at the current position. | `muted_guide_keeps` |
| WHEN the user mutes backing or launches it inaudibly | THEN continue advancing the source, click and guide. Unmuting reveals the current bar. | `muted_backing_start`, `muted_guide_keeps` |
| WHEN the user clears the selection | THEN end the shared arrangement at the switch boundary, clear section status and stop scheduling its counts. | `jump_replaces` |
| IF backing ends first | THEN keep advancing sections and announcing counts. A later jump or loop can bring audio back. | `audio_end_does` |
| IF sections end first | THEN clear the section and play the remaining backing as Tail. At audio end report Finished, retain the selection for restart and continue clicking. | `linked_guide_announces`, `audio_end_does` |

### Example timeline

For three bars of verse A, two of chorus and one unmatched section, with zero offset,
the following is the complete normal sequence. Each count occupies one bar.

| Transport bar | Section shown | Guide heard | Backing source bar |
|---|---|---|---|
| 1 | CountIn | Verse A, 2, 3, 4 | Silence |
| 2 | 0, bar 1 | Silence | 1 |
| 3 | 0, bar 2 | Silence | 2 |
| 4 | 0, bar 3 | Chorus, 2, 3, 4 | 3 |
| 5 | 1, bar 1 | Silence | 4 |
| 6 | 1, bar 2 | 1, 2, 3, 4 | 5 |
| 7 | 2, bar 1 | Silence | 6 |
| 8 | Tail if audio remains | Silence | 7 |

## Transport, clock and click

| User action or condition | Observable result | Test filter |
|---|---|---|
| WHEN created | THEN the clock, click and backing wait for Start. A pad can sound independently. | `toggle_parity`, `pad_attack_and_stop` |
| WHEN paused from Idle or repeatedly started or paused in the same state | THEN do nothing and send no duplicate event. A real change emits Playing or Paused. | `transport_is_idempotent` |
| WHEN paused during playback and resumed | THEN resume at the saved playback position. | `selection_borrows_pcm` |
| WHEN globally stopped while playing | THEN finish the bar and silence all buses from the next downbeat, even inside a block. | `selection_borrows_pcm` |
| WHEN stopped while idle or paused, or paused with stop pending | THEN stop immediately. Emit Stopped once. Further stops are harmless. Further starts, pauses and edits fail with `SamplerError::Stopped`. | `transport_is_idempotent` |
| WHEN settings are queued before rendering | THEN drain the bounded controller queue at the start of the next render block. A disconnected controller rejects sends. | `command_batches_are_bounded`, `queue_supersedes_whole` |
| WHEN a bar begins | THEN click immediately and every `rate × 30 / BPM` frames. Carry fractional time across pulses and bars. At 137 BPM pulse N lands at the nearest frame of `N × 1440000 / 137`. | `fractional_intervals`, `pulse_grid` |
| IF Weighted is selected | THEN play four hard/soft pairs in 4/4 and hard/soft/soft twice in 6/8. At 120 BPM the bars last 96,000 and 72,000 frames. | `pulse_grid` |
| IF Hard or Soft is selected | THEN use that sound on every subdivision. Overlapping clicks sum and earlier samples finish. | `gain_retargets_overlapping` |
| IF only one click sound exists | THEN only its matching mode is available. Both or neither allow every mode. | `validates_levels_envelopes` |
| WHEN BPM, meter or click mode changes | THEN apply the last value of each at the next downbeat, including the first if queued before playback. Do not move the already scheduled downbeat. | `pulse_grid` |
| IF BPM is outside 20–400 inclusive, non-finite, or puts pulses less than one output frame apart | THEN reject it and preserve the valid request. | `invalid_commands_leave` |

## Count-ins and cue matching

| User action or condition | Observable result | Test filter |
|---|---|---|
| WHEN a manual count is requested | THEN use the next bar after playback has begun, once. A request before Start waits through bar one. Last request wins. | `manual_count_overrides` |
| WHEN counting 4/4 | THEN in default timing speak 1–4 on pulses 0, 2, 4 and 6. In 6/8 speak 1–6 on successive pulses. | `linked_guide_announces`, `manual_count_overrides` |
| IF a title matches | THEN replace only “one” with the title. IF unmatched THEN use ordinary numbers. Missing numbers leave holes without shifting later numbers. | `linked_guide_announces` |
| WHEN matching a section | THEN lowercase, collapse runs of non-alphanumeric characters to spaces and trim. Pick the longest nonempty normalized prefix, even inside a word. “VERSE--A 2” matches “verse a” ahead of “verse”. | `linked_guide_announces`, `late_registration` |
| WHEN cues arrive after the song | THEN refresh matches for registered sections and keep occupied number slots. For a stereo sample clamp each input channel to ±1, average and send the mono voice equally to both channels. | `late_registration` |
| IF a manual count coincides with an automatic count | THEN use the manual count without moving the section boundary. | `manual_count_overrides`, `long_pickup` |
| IF a title has a nonzero anchor | THEN begin before the downbeat and avoid a second trigger on it. The sampler starts the 64-frame fixture anchor 65 frames early. Replacing the plan with a plain count cuts the early voice and restores “one”. | `manual_count_overrides`, `canceling_a_title` |
| IF a requested title ID is missing | THEN reject the request. | `invalid_commands_leave` |

## Selection, offsets and pitch

| User action or condition | Observable result | Test filter |
|---|---|---|
| WHEN selecting before playback | THEN expose a pending selection without starting transport. Consume it on the first rendered downbeat. Later selections wait for the next bar. Selecting the same song restarts its sequence. | `linked_guide_announces` |
| WHEN toggling twice before a boundary | THEN cancel both toggles. A single toggle acts on the pending selection first, otherwise clears a playing song or restarts the last song when cleared or finished. | `toggle_parity`, `audio_end_does` |
| WHEN determining the first bar | THEN add the signed frame offset to `round(beat_offset × source_rate × 60 / source_BPM)`. Negative positions are silent. With no lead-in start at the lesser of zero and the combined offset. | `toggle_parity` |
| IF sections, guide enablement or a manual count require a lead-in | THEN reserve at least one bar and enough whole bars to fit the positive offset. Start at the anchor minus those bars. Play any pickup audio and defer the count to the last lead-in bar. | `long_pickup`, `muted_guide_keeps` |
| WHEN BPM changes during playback | THEN follow the performance to source tempo ratio while preserving pitch and source alignment. | `stretch_preserves_tempo`, `jump_pickup_uses` |
| WHEN the shared key changes | THEN change track pitch without restarting sections or changing duration. In default timing the new key is visible on the next render block. Track displacement uses the nearest interval in −6 through +5 semitones. | `key_changes_are_visible` |
| IF a track ID is duplicate, section length is zero, tempo invalid or combined offset overflows or reaches EOF | THEN reject registration. Unknown selections fail without displacing a pending valid selection. | `invalid_commands_leave` |

## Jumps, loops and simultaneous commands

| User action or condition | Observable result | Test filter |
|---|---|---|
| WHEN showing section progress | THEN use zero-based section indexes and one-based bar numbers. Emit `SectionChanged` when the guide or section changes and `SectionCleared` when it ends. A repeated loop has no duplicate section event. | `linked_guide_announces`, `late_loop_targets` |
| WHEN entering the final bar | THEN announce the next section, or the current one if looping. A one-bar section announces immediately. The last non-looping section has no outgoing count. | `one_bar_sections`, `late_loop_targets` |
| WHEN looping | THEN finish every bar of the section, seek back to its start, reset the bar display and repeat until disabled. On exit continue into the following section. | `late_loop_targets` |
| IF loop is requested during opening | THEN apply to the first section. IF a non-looping section is entering its final bar with a successor or has already announced it THEN target that successor. | `jump_replaces`, `late_loop_targets` |
| WHEN multiple jumps arrive | THEN use the last destination at section end. Count into it over the outgoing section. Clear the old loop unless the new jump requests one. | `jump_replaces`, `jump_counts_into` |
| WHEN seeking linked audio | THEN crossfade into the available pickup before the destination. Sequential playback stays continuous. | `backward_jump_fades`, `jump_pickup_uses` |
| IF a jump has no selection or an unknown section | THEN emit a skip with the reason and continue. A valid ordinary jump reports SectionJumped before SectionChanged. | `missing_selection_reports`, `coordinated_change_is_atomic`, `jump_replaces` |
| WHEN a coordinated next-bar change is pending | THEN reject a second with `SamplerError::Busy`. Reject clear plus jump immediately. Consume the change only after playback has begun. | `coordinated_change_is_atomic`, `invalid_commands_leave` |
| IF the coordinated destination fails | THEN skip the whole bundle, report its ID and reason and still process a valid standalone jump. IF valid THEN override simple settings, mark a competing jump Superseded, report NextBarApplied and then any section change. | `coordinated_change_is_atomic` |
| WHEN launching with explicit key, tempo, meter and audibility | THEN start or resume, mute backing immediately, select the key, and commit tempo, meter, song and audibility at the downbeat. A second pending launch fails. A forced plain count does not unmute the guide. | `coordinated_start_mutes`, `muted_backing_start` |

## Pad performance

| User action or condition | Observable result | Test filter |
|---|---|---|
| WHEN the first pad is loaded | THEN select its native key and UUID. Start silent with volume and brightness 1, attack and release both 5,039 ms. | `pad_attack_and_stop` |
| WHEN the pad starts | THEN start at zero gain and fade in over the attack time. | `pad_attack_and_stop` |
| WHEN the pad gets stopped | THEN mark playing false immediately, retain selection, and fade out from the current level over release, even halfway through attack. Keep active true while voices or EQ tail remain. Repeating Stop does not restart the fade. | `pad_attack_and_stop` |
| WHEN timing an envelope | THEN use at least 5 ms, rounded to whole output frames, even for zero. At fraction t the attack proportion is `t²(3−2t)`. Release follows the reverse curve. At 25%, 50%, 75% of release retain 84.375%, 50%, 15.625% of starting gain. | `pad_attack_and_stop`, `pad_change_crossfades` |
| WHEN clearing the pad by selecting none | THEN release the voice and retain the selection for restart. | `pad_change_crossfades` |
| WHEN changing pad or key during playback | THEN release the old voice at its old pitch and attack a new one. Changing pad alone retains the selected key. A combined change creates a single new selection. | `pad_change_crossfades` |
| WHEN changing selection while stopped | THEN stay stopped. Next Start uses the latest selection and brightness. | `pad_change_crossfades` |
| WHEN switching faster than releases finish | THEN bound overlap to four voices, shorten the quietest releasing voice to at most 10 ms when space is needed, and limit overlap against the 0.75 pre-EQ peak budget. | `callback_does_not_use_the_rust_heap` |
| WHEN playing a pitched pad | THEN advance at `2^((target_index − root_index)/12)`, C = 0 through B = 11. Keep channels aligned and attenuate content above output Nyquist. | `interpolates_both`, `wide_intervals` |
| WHEN reaching the end of a pad | THEN loop continuously. For overlap length L mix tail with head at `t = offset/L` using weights `1−t, t` or `cos(πt/2), sin(πt/2)` for equal power. Resume at frame L and preserve fractional progress. | `blends_both_curves`, `interpolates_both` |
| WHEN volume changes | THEN smooth pad gain changes over 20 ms from the current value. | `pad_mute_advances` |
| WHEN brightness changes | THEN clamp finite inputs to 0–1, move the low-pass cutoff logarithmically between 250 and 15,000 Hz by default, respect bandwidth limits and smooth with the default 50 ms setting. Keep voice progress. | `brightness_maps`, `smoothing_respects`, `pad_change_crossfades` |
| IF envelopes are negative or non-finite, brightness non-finite, or volume outside 0–1 | THEN reject before rendering. Initial EQ brightness must already be in range, with positive increasing cutoffs and positive smoothing. | `pad_invalid_parameters` |
| IF a pad is invalid | THEN reject empty samples, non-finite gains, nil or duplicate IDs and overlaps longer than half the clip. | `cue_track_and_pad_validation` |

## Mixing and output

| User action or condition | Observable result | Test filter |
|---|---|---|
| WHEN changing a click, guide or track level | THEN apply the new level to ongoing playback at the next block. Linear levels must be in the range 0–1. | `gain_retargets_overlapping`, `validates_levels_envelopes` |
| WHEN muting a bus | THEN gate its output while retaining level and playback position. A pad mute does not trigger release. | `muted_guide_keeps` |
| WHEN several buses share a destination | THEN sum signals on shared channels and silence unused channels. Reject invalid routes before writing. | `shared_channels_sum`, `invalid_mixes_fail`, `routes_borrowed_sample` |
| IF the backend reports an underrun or device loss | THEN report an underrun. On device loss select a ready standby or wait for an interface and retry. | `loss_uses_standby` |
