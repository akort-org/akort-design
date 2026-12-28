use super::*;
use crate::fixtures::INTER_FONT_TTF;
use crate::ir::RgbaImage;
use crate::limits::ReservationHandle;
use crate::raster::encode_rgba_png_deterministic;

const PLAY: [u32; 2] = [0x25B6, 0xFE0F];

fn unavailable_reason(fonts: &mut EmojiFonts, code_points: &[u32]) -> String {
    let budget = RequestMemoryBudget::default();
    let raster = fonts.rasterize(code_points, 18.0, &budget).unwrap();
    assert_eq!(budget.current_bytes(), 0);
    match raster {
        EmojiRaster::Unavailable(reason) => reason,
        EmojiRaster::Image { image, .. } => panic!("unexpected image {image:?}"),
    }
}

fn pixels(width: u32, height: u32, rgba: Vec<u8>) -> EmojiPixels {
    let reservation = RequestMemoryBudget::default()
        .try_reserve(rgba.capacity())
        .unwrap();
    EmojiPixels {
        width,
        height,
        rgba,
        reservation,
    }
}

fn straight_png(width: u32, height: u32, pixels: Vec<u8>) -> Vec<u8> {
    encode_rgba_png_deterministic(&RgbaImage {
        width,
        height,
        pixels,
        budget_guard: ReservationHandle::default(),
    })
    .unwrap()
}

#[test]
fn without_a_color_font_the_emoji_is_unavailable() {
    let mut fonts = EmojiFonts::from_database_for_source(&Database::new(), EmojiSource::Auto);
    let reason = unavailable_reason(&mut fonts, &PLAY);
    assert!(
        reason.contains("no color emoji font is installed"),
        "{reason}"
    );
    assert!(reason.contains("auto"), "{reason}");

    let mut db = Database::new();
    db.load_font_data(INTER_FONT_TTF.to_vec());
    assert_eq!(db.len(), 1);
    let mut fonts = EmojiFonts::from_database_for_source(&db, EmojiSource::Auto);
    assert!(fonts.faces.is_empty(), "Inter has no color tables");
    unavailable_reason(&mut fonts, &PLAY);
}

#[test]
fn explicit_sources_name_what_was_requested_when_missing_or_unusable() {
    let mut apple = EmojiFonts::from_database_for_source(&Database::new(), EmojiSource::Apple);
    let reason = unavailable_reason(&mut apple, &PLAY);
    assert!(
        reason.contains("apple") && reason.contains(FIGMA_EMOJI_FAMILY),
        "{reason}"
    );

    let mut noto = EmojiFonts::from_database_for_source(&Database::new(), EmojiSource::Noto);
    let reason = unavailable_reason(&mut noto, &PLAY);
    assert!(
        reason.contains("noto") && reason.contains(NOTO_EMOJI_FAMILY),
        "{reason}"
    );

    let dir = tempfile::tempdir().expect("dir");
    let budget = RequestMemoryBudget::default();
    let missing = dir.path().join("missing.ttf");
    let res = rasterize_emoji(&PLAY, 18.0, &EmojiSource::FontFile(missing), &[], &budget).unwrap();
    let EmojiRaster::Unavailable(reason) = res else {
        panic!("expected unavailable");
    };
    assert!(reason.contains("missing.ttf"), "{reason}");

    let plain = dir.path().join("Inter.ttf");
    std::fs::write(&plain, INTER_FONT_TTF).expect("write inter");
    let res = rasterize_emoji(&PLAY, 18.0, &EmojiSource::FontFile(plain), &[], &budget).unwrap();
    let EmojiRaster::Unavailable(reason) = res else {
        panic!("expected unavailable");
    };
    assert!(
        reason.contains("Inter.ttf") && reason.contains("no color"),
        "{reason}"
    );
}

#[test]
fn surrogate_code_points_are_unavailable() {
    let mut fonts = EmojiFonts::from_database_for_source(&Database::new(), EmojiSource::Auto);
    let reason = unavailable_reason(&mut fonts, &[0xD83D]);
    assert!(reason.contains("invalid Unicode scalar"), "{reason}");
}

#[test]
fn png_bitmaps_are_premultiplied_and_bgra_ones_reordered() {
    let budget = RequestMemoryBudget::default();
    let png = straight_png(2, 1, vec![200, 100, 50, 128, 90, 80, 70, 0]);
    let decoded = decode_bitmap(&BitmapData::Png(&png), [2, 1], &budget)
        .unwrap()
        .unwrap();
    assert_eq!((decoded.width, decoded.height), (2, 1));
    assert_eq!(decoded.rgba, [100, 50, 25, 128, 0, 0, 0, 0]);

    let bgra = BitmapData::Bgra(&[10, 20, 30, 40]);
    let decoded = decode_bitmap(&bgra, [1, 1], &budget).unwrap().unwrap();
    assert_eq!(decoded.rgba, [30, 20, 10, 40]);
    assert!(decode_bitmap(&bgra, [2, 1], &budget).unwrap().is_err());
    assert!(decode_bitmap(&bgra, [0, 1], &budget).unwrap().is_err());
}

#[test]
fn broken_png_is_unavailable_but_a_spent_budget_is_an_error() {
    let png = straight_png(2, 2, vec![255; 16]);
    let cut = BitmapData::Png(&png[..png.len() / 2]);
    let roomy = RequestMemoryBudget::default();
    assert!(decode_bitmap(&cut, [2, 2], &roomy).unwrap().is_err());

    let spent = RequestMemoryBudget::new(8);
    let err = decode_bitmap(&BitmapData::Png(&png), [2, 2], &spent).unwrap_err();
    assert!(matches!(err, DesignError::LimitExceeded { .. }), "{err}");
}

#[test]
fn halving_averages_boxes_until_twice_the_target() {
    let row = [
        [0, 0, 0, 0],
        [8, 4, 0, 8],
        [40, 40, 40, 40],
        [40, 40, 40, 40],
    ]
    .concat();
    let halved = pixels(4, 2, row.repeat(2)).reduced_for(1.0).unwrap();
    assert_eq!((halved.width, halved.height), (2, 1));
    assert_eq!(halved.rgba, [4, 2, 0, 4, 40, 40, 40, 40]);
    assert_eq!(halved.reservation.bytes(), halved.rgba.capacity());

    let size = |width: u32, height: u32, target_px: f32| {
        let rgba = vec![255; (width * height * 4) as usize];
        let reduced = pixels(width, height, rgba).reduced_for(target_px).unwrap();
        assert!(reduced.rgba.iter().all(|v| *v == 255));
        (reduced.width, reduced.height)
    };
    assert_eq!(size(136, 128, 18.0), (68, 64));
    assert_eq!(size(136, 128, 40.0), (136, 128));
    assert_eq!(size(136, 128, 1.0), (17, 16));
}

#[test]
fn side_padding_is_trimmed_to_the_square_artwork_only_when_transparent() {
    let trimmed = |width: u32, height: u32, rgba: Vec<u8>| {
        let mut pixels = pixels(width, height, rgba);
        pixels.trim_side_padding();
        assert_eq!(
            rgba_len([pixels.width, pixels.height]),
            Some(pixels.rgba.len())
        );
        (pixels.width, pixels.height, pixels.rgba)
    };
    let (clear, ink) = ([0; 4], |v: u8| [v; 4]);

    let padded = [clear, ink(1), ink(2), clear, clear, ink(3), ink(4), clear].concat();
    let artwork = [ink(1), ink(2), ink(3), ink(4)].concat();
    assert_eq!(trimmed(4, 2, padded), (2, 2, artwork.clone()));
    let odd = [ink(1), ink(2), clear, ink(3), ink(4), clear].concat();
    assert_eq!(trimmed(3, 2, odd), (2, 2, artwork.clone()));

    // A drawing that is narrower than the square keeps the rest of its padding.
    let narrow = [clear, clear, ink(1), clear, clear, clear, ink(2), clear].concat();
    let kept = [clear, ink(1), clear, ink(2)].concat();
    assert_eq!(trimmed(4, 2, narrow), (2, 2, kept));

    for column in [0, 3] {
        let mut wide = vec![0; 4 * 2 * 4];
        wide[4 * (4 + column) + 3] = 1;
        assert_eq!(trimmed(4, 2, wide.clone()), (4, 2, wide));
    }
    assert_eq!(trimmed(2, 2, artwork.clone()), (2, 2, artwork));
    assert_eq!(trimmed(1, 2, vec![0; 8]), (1, 2, vec![0; 8]));
}

#[test]
fn raster_reservation_covers_exactly_the_shared_pixels() {
    let raster = pixels(2, 2, vec![7; 16])
        .into_raster(FIGMA_EMOJI_FAMILY.to_owned())
        .unwrap();
    let EmojiRaster::Image {
        image,
        family,
        _reservation: reservation,
    } = raster
    else {
        panic!("expected an image");
    };
    assert_eq!(family, FIGMA_EMOJI_FAMILY);
    assert!(is_figma_emoji_family(&family));
    assert!(!is_figma_emoji_family(NOTO_EMOJI_FAMILY));
    assert_eq!((image.width(), image.height()), (2, 2));
    assert_eq!(reservation.bytes(), image.rgba().len());
}

#[test]
fn font_dir_changes_invalidate_emoji_cache_and_empty_results_are_not_pinned() {
    let dir = tempfile::tempdir().expect("dir");
    let dirs = [dir.path().to_path_buf()];
    let key_empty = EmojiCacheKey::for_request(&EmojiSource::Apple, &dirs);

    let budget = RequestMemoryBudget::default();
    let res = rasterize_emoji(&PLAY, 18.0, &EmojiSource::Apple, &dirs, &budget).unwrap();
    assert!(matches!(res, EmojiRaster::Unavailable(_)));
    assert!(
        !emoji_cache().lock().unwrap().contains_key(&key_empty),
        "empty emoji font lookup must not be pinned in the process cache"
    );

    let font_path = dir.path().join("Added.ttf");
    std::fs::write(&font_path, INTER_FONT_TTF).expect("write font");
    let key_added = EmojiCacheKey::for_request(&EmojiSource::Apple, &dirs);
    assert_ne!(
        key_empty, key_added,
        "adding a font file to a font dir must change the emoji cache key"
    );

    let grown = [INTER_FONT_TTF, &[0]].concat();
    std::fs::write(&font_path, grown).expect("grow font");
    let key_grown = EmojiCacheKey::for_request(&EmojiSource::Apple, &dirs);
    assert_ne!(
        key_added, key_grown,
        "modifying a font file in a font dir must change the emoji cache key"
    );
}

#[test]
fn explicit_font_file_reserves_from_request_budget_before_reading() {
    let dir = tempfile::tempdir().expect("dir");
    let font_path = dir.path().join("Inter.ttf");
    std::fs::write(&font_path, INTER_FONT_TTF).expect("write font");

    let tiny_budget = RequestMemoryBudget::new(1024);
    let err = rasterize_emoji(
        &PLAY,
        18.0,
        &EmojiSource::FontFile(font_path),
        &[],
        &tiny_budget,
    )
    .expect_err("reading an explicit font file larger than budget must fail with LimitExceeded");
    assert!(matches!(err, DesignError::LimitExceeded { .. }), "{err}");
    assert_eq!(tiny_budget.current_bytes(), 0);
}

#[cfg(unix)]
#[test]
fn explicit_font_file_refuses_fifo_and_directory_without_blocking() {
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = tempfile::tempdir().expect("dir");
    let budget = RequestMemoryBudget::default();
    let dir_res = rasterize_emoji(
        &PLAY,
        18.0,
        &EmojiSource::FontFile(dir.path().to_path_buf()),
        &[],
        &budget,
    )
    .unwrap();
    let EmojiRaster::Unavailable(dir_msg) = dir_res else {
        panic!("expected unavailable for directory");
    };
    assert!(dir_msg.contains("not a regular file"), "{dir_msg}");

    let fifo = dir.path().join("emoji.fifo");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo");
    assert!(status.success(), "mkfifo failed");

    let fifo_for_thread = fifo.clone();
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let budget = RequestMemoryBudget::default();
        let res = rasterize_emoji(
            &PLAY,
            18.0,
            &EmojiSource::FontFile(fifo_for_thread),
            &[],
            &budget,
        );
        let _ = tx.send(res);
    });
    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(Ok(EmojiRaster::Unavailable(msg))) => {
            assert!(msg.contains("not a regular file"), "{msg}");
            handle.join().expect("join thread");
        }
        Ok(other) => {
            handle.join().expect("join thread");
            panic!("expected Unavailable(not a regular file), got {other:?}");
        }
        Err(_) => {
            // Unblock the reader thread cleanly before panicking.
            let _ = std::fs::OpenOptions::new().write(true).open(&fifo);
            let _ = handle.join();
            panic!("rasterize_emoji blocked on FIFO instead of refusing non-regular file");
        }
    }
}
