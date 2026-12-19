#![cfg(feature = "shared")]

use samplerlib::shared::{AudioBlock, AudioBlockLengthMismatch, Bus};

#[test]
fn audio_block_rejects_mismatched_output_lengths() {
    for short in 0..4 {
        let mut buffers = [[[0.0; 2]; 2]; 4];
        let [click, guide, track, pad] =
            std::array::from_fn(|index| 2 - usize::from(index == short));
        let [click_buf, guide_buf, track_buf, pad_buf] = &mut buffers;
        let error = AudioBlock::new(
            &mut click_buf[..click],
            &mut guide_buf[..guide],
            &mut track_buf[..track],
            &mut pad_buf[..pad],
        )
        .unwrap_err();
        assert_eq!(error, AudioBlockLengthMismatch);
    }
}

#[test]
fn audio_block_exposes_the_original_output_slices_in_order() {
    let mut buffers = [[[0.0; 2]; 2]; 4];
    let [click, guide, track, pad] = &mut buffers;
    let empty = AudioBlock::new(
        &mut click[..0],
        &mut guide[..0],
        &mut track[..0],
        &mut pad[..0],
    )
    .unwrap();
    assert!(empty.into_slices().iter().all(|slice| slice.is_empty()));

    let block = AudioBlock::new(click, guide, track, pad).unwrap();
    for (bus, output) in Bus::ALL.into_iter().zip(block.into_slices()) {
        output.fill([bus as usize as f32 + 1.0; 2]);
    }
    assert_eq!(
        buffers,
        [[[1.0; 2]; 2], [[2.0; 2]; 2], [[3.0; 2]; 2], [[4.0; 2]; 2]]
    );
}
