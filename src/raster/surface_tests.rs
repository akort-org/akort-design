use super::*;

fn image(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> RgbaImage {
    let places = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    RgbaImage {
        width,
        height,
        pixels: places.flat_map(|(x, y)| pixel(x, y)).collect(),
        budget_guard: ReservationHandle::default(),
    }
}

fn flat(width: u32, height: u32) -> RgbaImage {
    image(width, height, |x, y| match (x / 50 + y / 30) % 3 {
        0 => [250, 250, 251, 255],
        1 => [37, 99, 235, (x % 256) as u8],
        _ => [0; 4],
    })
}

/// Bytes that no filter and no codec makes shorter.
fn noise(width: u32, height: u32) -> RgbaImage {
    image(width, height, |x, y| {
        let mut state = u64::from(y * width + x + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        state ^= state >> 29;
        state = state.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        ((state >> 32) as u32).to_le_bytes()
    })
}

fn decoded(png: &[u8]) -> Vec<u8> {
    image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .unwrap()
        .to_rgba8()
        .into_raw()
}

fn encode(picture: &RgbaImage, limit: usize) -> DesignResult<(Vec<u8>, usize)> {
    let budget = RequestMemoryBudget::new(limit);
    let encoded = encode_rgba_png_deterministic_budgeted(picture, &budget);
    let encoded = encoded.map(|(png, reservation)| {
        assert!(reservation.bytes() >= png.capacity());
        (png, budget.peak_bytes())
    });
    assert_eq!(budget.current_bytes(), 0, "a charge stayed");
    encoded
}

#[test]
fn both_codecs_keep_every_pixel_and_repeat_their_bytes() {
    for (width, height) in [(1, 1), (3, 1), (1, 300), (257, 129), (9000, 3)] {
        for picture in [flat(width, height), noise(width, height)] {
            let png = encode_rgba_png_deterministic(&picture).unwrap();
            assert_eq!(decoded(&png), picture.pixels, "{width}x{height}");
            assert_eq!(png, encode_rgba_png_deterministic(&picture).unwrap());
        }
    }
}

#[test]
fn only_a_picture_that_the_fast_codec_would_enlarge_gets_the_compact_one() {
    let budget = RequestMemoryBudget::default();
    let with = |codec, picture: &RgbaImage, max_len| {
        let encoded = encode_with(codec, picture, &budget, max_len).unwrap();
        encoded.map(|(png, _)| png)
    };
    let picture = flat(400, 300);
    let fast = with(PngCodec::Fast, &picture, usize::MAX).unwrap();
    assert_eq!(encode_rgba_png_deterministic(&picture).unwrap(), fast);
    assert_eq!(with(PngCodec::Fast, &picture, fast.len()).unwrap(), fast);
    assert!(with(PngCodec::Fast, &picture, fast.len() - 1).is_none());

    let picture = noise(400, 300);
    let raw = picture.pixels.len();
    let compact = with(PngCodec::Compact, &picture, usize::MAX).unwrap();
    assert!(with(PngCodec::Fast, &picture, usize::MAX).unwrap().len() > raw * 5 / 4);
    assert_eq!(encode_rgba_png_deterministic(&picture).unwrap(), compact);
    assert!(
        compact.len() < raw + raw / 100,
        "{} of {raw}",
        compact.len()
    );
}

/// fdeflate unwraps its last writes, so a refusal that reached it would panic.
#[test]
fn a_refused_write_raises_the_flag_but_never_fails() {
    for (limit, max_len) in [(4096, usize::MAX), (1 << 20, 4096)] {
        let budget = RequestMemoryBudget::new(limit);
        let stopped = Cell::new(false);
        let mut sink = BudgetedVecWriter::new(&budget, max_len, &stopped).unwrap();
        sink.write_all(&[1; 4096]).unwrap();
        assert!(!stopped.get());
        sink.write_all(&[2]).unwrap();
        assert!(stopped.get());
        sink.write_all(&[3; 9000]).unwrap();
        assert_eq!(sink.buf, [1; 4096]);
        match sink.refusal {
            Some(Refusal::Budget(DesignError::LimitExceeded { .. })) => assert_eq!(limit, 4096),
            Some(Refusal::TooLong) => assert_eq!(max_len, 4096),
            ref other => panic!("{other:?}"),
        }
    }
}

#[test]
fn every_budget_below_the_peak_fails_cleanly() {
    let picture = flat(53, 31);
    let (png, peak) = encode(&picture, usize::MAX >> 1).unwrap();
    let scratch = PngCodec::Fast.scratch_bytes(53 * 4);
    assert!(peak >= scratch + png.len());
    let mut refused = 0;
    for limit in scratch..=peak {
        match encode(&picture, limit) {
            Ok((same, _)) => assert_eq!(same, png),
            Err(DesignError::LimitExceeded { limit, .. }) => {
                assert_eq!(limit, "MAX_PEAK_REQUEST_BYTES");
                refused += 1;
            }
            Err(error) => panic!("{limit}: {error}"),
        }
    }
    assert!(refused >= png.len());
    assert!(encode(&picture, scratch - 1).is_err());
}

/// Its residuals repeat, which only the compact codec makes use of.
#[test]
fn a_picture_whose_fast_file_exceeds_the_budget_still_gets_the_compact_one() {
    let picture = image(1024, 1024, |x, y| [(22 * (x + y + 1) % 256) as u8; 4]);
    let budget = RequestMemoryBudget::new(1 << 20);
    let fast = encode_with(PngCodec::Fast, &picture, &budget, picture.pixels.len());
    assert!(matches!(fast, Err(DesignError::LimitExceeded { .. })));
    let (png, _) = encode(&picture, 1 << 20).unwrap();
    assert_eq!(decoded(&png), picture.pixels);
}

#[test]
fn every_length_limit_stops_the_fast_codec_cleanly() {
    let picture = flat(53, 31);
    let budget = RequestMemoryBudget::default();
    let whole = encode_with(PngCodec::Fast, &picture, &budget, usize::MAX);
    let len = whole.unwrap().unwrap().0.len();
    for max_len in 0..=len {
        let encoded = encode_with(PngCodec::Fast, &picture, &budget, max_len).unwrap();
        assert_eq!(encoded.is_some(), max_len == len, "{max_len} of {len}");
    }
    assert_eq!(budget.current_bytes(), 0);
}
