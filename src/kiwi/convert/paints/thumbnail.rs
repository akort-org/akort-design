//! Hashes of the images that a paint names: its `image` and its `imageThumbnail` both resolve here.

use crate::kiwi::convert::wire_images::WireImages;
use std::collections::BTreeMap;

use crate::kiwi::convert::utf::hex_or_utf8_bytes;
use crate::kiwi::schema_table::KiwiValue;

pub(in crate::kiwi::convert) fn resolve_imported_image_hash(
    wire_hex: &str,
    wire_to_sha256: &BTreeMap<String, String>,
) -> String {
    let lower = wire_hex.to_ascii_lowercase();
    wire_to_sha256.get(&lower).cloned().unwrap_or(lower)
}

pub(in crate::kiwi::convert) fn resolve_export_image_wire_key(
    asset_hash: &str,
    sha256_to_wire: &WireImages,
) -> String {
    let key = crate::assets::normalize_asset_hash(asset_hash)
        .unwrap_or_else(|| asset_hash.to_ascii_lowercase());
    sha256_to_wire.get(&key).cloned().unwrap_or(key)
}

pub(in crate::kiwi::convert) fn remap_raw_paint_image_hash(
    paint: &mut KiwiValue,
    sha256_to_wire: &WireImages,
) {
    let KiwiValue::Object(pm) = paint else {
        return;
    };
    let Some(KiwiValue::Object(img)) = pm.get_mut("image") else {
        return;
    };
    let Some(KiwiValue::Bytes(bytes)) = img.get_mut("hash") else {
        return;
    };
    let hex_key = hex::encode(&*bytes);
    if let Some(wire_key) = sha256_to_wire.get(&hex_key) {
        *bytes = hex_or_utf8_bytes(wire_key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hashes_map_both_ways_and_unknown_ones_are_only_lowercased() {
        let wire = "ab".repeat(20);
        let sha256 = "cd".repeat(32);
        let imported = BTreeMap::from([(wire.clone(), sha256.clone())]);
        let exported = WireImages::from_names([(&sha256, &wire)]);

        let upper = wire.to_ascii_uppercase();
        assert_eq!(resolve_imported_image_hash(&upper, &imported), sha256);
        assert_eq!(resolve_imported_image_hash("EF01", &imported), "ef01");

        for spelling in [sha256.clone(), format!("assets/{sha256}.png")] {
            assert_eq!(resolve_export_image_wire_key(&spelling, &exported), wire);
        }
        assert_eq!(resolve_export_image_wire_key("EF01", &exported), "ef01");
    }

    #[test]
    fn a_raw_paint_gets_the_wire_hash_of_its_image() {
        let paint = |hash: Vec<u8>| {
            let image = BTreeMap::from([("hash".to_owned(), KiwiValue::Bytes(hash))]);
            KiwiValue::Object(BTreeMap::from([(
                "image".to_owned(),
                KiwiValue::Object(image),
            )]))
        };
        let exported = WireImages::from_names([(&"cd".repeat(32), &"ab".repeat(20))]);
        for (hash, expected) in [
            (vec![0xCD; 32], vec![0xAB; 20]),
            (vec![0x01; 32], vec![0x01; 32]),
        ] {
            let mut raw = paint(hash);
            remap_raw_paint_image_hash(&mut raw, &exported);
            assert_eq!(raw, paint(expected));
        }
    }
}
