use super::*;

#[test]
fn interpolates_both_channels_with_the_same_fraction() {
    let sample = Pad {
        samples: &[[0.0, 0.0], [0.25, -0.5], [0.5, -1.0], [0.25, -0.5]],
        ..Pad::default()
    };
    let mut cursor = Cursor {
        position: 1.25,
        wrapped: false,
    };
    assert_eq!(cursor.linear(&sample), [0.3125, -0.625]);
    cursor.position = 3.5;
    assert_eq!(cursor.linear(&sample), [0.125, -0.25]);
    cursor.advance(&sample, 13.25);
    assert_eq!(cursor.position, 0.75);
    assert_eq!(cursor.linear(&sample), [0.1875, -0.375]);
}

#[test]
fn blends_both_curves_and_wraps_after_the_overlap() {
    for crossfade in [LoopCrossfade::Linear, LoopCrossfade::EqualPower] {
        let pcm: [StereoFrame; 12] = std::array::from_fn(|frame| {
            let left = if frame < 5 { 0.4 } else { -0.2 };
            [left, -left / 2.0]
        });
        let sample = Pad {
            samples: &pcm,
            loop_crossfade_frames: 3,
            crossfade,
            ..Pad::default()
        };
        let expected = match crossfade {
            LoopCrossfade::Linear => 0.0,
            LoopCrossfade::EqualPower => -0.2 * (PI / 6.0).cos() + 0.4 * (PI / 6.0).sin(),
        };
        assert!((sample.frame(10)[0] - expected as f32).abs() < 1e-6);
        let mut cursor = Cursor {
            position: 11.9999,
            wrapped: false,
        };
        let left_limit = cursor.linear(&sample);
        cursor.advance(&sample, 0.0002);
        let right_limit = cursor.linear(&sample);
        assert!(cursor.wrapped);
        assert!((cursor.position - 3.0001).abs() < 1e-10);
        assert!((right_limit[0] - left_limit[0]).abs() < 0.001);
        assert_eq!(left_limit[1], -0.5 * left_limit[0]);
        assert_eq!(right_limit[1], -0.5 * right_limit[0]);
        cursor.advance(&sample, 18.1999);
        assert!((cursor.position - 3.2).abs() < 1e-10);
    }
}
