use std::sync::{Arc, Barrier};
use std::thread;

use super::{CosmicTextShaper, FontState};
use crate::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use crate::limits::RequestMemoryBudget;

#[test]
fn embedded_shapers_share_initial_font_state() {
    let a = CosmicTextShaper::new();
    let b = CosmicTextShaper::new();
    let budgeted = CosmicTextShaper::new_with_budget(RequestMemoryBudget::default()).unwrap();
    let state_a = a.font_state().unwrap();
    let state_b = b.font_state().unwrap();
    let state_budgeted = budgeted.font_state().unwrap();
    assert_eq!(state_a.generation, 0);
    assert_eq!(state_a, state_b);
    assert_eq!(state_a, state_budgeted);
    assert_eq!(state_a.digest.len(), 64);
}

#[test]
fn bytes_only_shaper_tracks_accepted_fonts_only() {
    let a = CosmicTextShaper::from_font_bytes_only(vec![INTER_FONT_TTF.to_vec()]);
    let b = CosmicTextShaper::from_font_bytes_only(vec![
        INTER_FONT_TTF.to_vec(),
        b"not-a-font".to_vec(),
    ]);
    let c = CosmicTextShaper::from_font_bytes_only(vec![JETBRAINS_MONO_FONT_TTF.to_vec()]);
    let embedded = CosmicTextShaper::new();

    let sa = a.font_state().unwrap();
    let sb = b.font_state().unwrap();
    let sc = c.font_state().unwrap();
    let se = embedded.font_state().unwrap();
    assert_eq!(sa, sb);
    assert_ne!(sa.digest, sc.digest);
    assert_ne!(sa.digest, se.digest);
    assert_eq!(sa.generation, 0);
}

#[test]
fn runtime_font_load_raises_generation_and_updates_digest() {
    let shaper = CosmicTextShaper::new();
    let before = shaper.font_state().unwrap();
    assert!(shaper.font_fingerprint().is_none());

    let rejected = shaper.try_load_font_bytes(b"not-a-font".to_vec()).unwrap();
    assert!(rejected.is_empty());
    assert_eq!(shaper.font_state().unwrap(), before);

    let first_ids = shaper
        .try_load_font_bytes(JETBRAINS_MONO_FONT_TTF.to_vec())
        .unwrap();
    assert!(!first_ids.is_empty());
    let after_first = shaper.font_state().unwrap();
    assert_eq!(after_first.generation, before.generation + 1);
    assert_ne!(after_first.digest, before.digest);
    assert!(shaper.font_fingerprint().is_none());

    let other = CosmicTextShaper::new();
    other
        .try_load_font_bytes(JETBRAINS_MONO_FONT_TTF.to_vec())
        .unwrap();
    assert_eq!(other.font_state().unwrap(), after_first);

    let second_ids = shaper.load_font_bytes(INTER_FONT_TTF.to_vec());
    assert!(!second_ids.is_empty());
    let after_second = shaper.font_state().unwrap();
    assert_eq!(after_second.generation, after_first.generation + 1);
    assert_ne!(after_second.digest, after_first.digest);
}

#[test]
fn rejected_budget_load_leaves_font_state_unchanged() {
    let budget = RequestMemoryBudget::new(INTER_FONT_TTF.len() + JETBRAINS_MONO_FONT_TTF.len() + 4);
    let shaper = CosmicTextShaper::new_with_budget(budget).unwrap();
    let before = shaper.font_state().unwrap();
    assert!(
        shaper
            .try_load_font_bytes(JETBRAINS_MONO_FONT_TTF.to_vec())
            .is_err()
    );
    assert_eq!(shaper.font_state().unwrap(), before);
}

#[test]
fn concurrent_font_loads_advance_generation_atomically() {
    let shaper = Arc::new(CosmicTextShaper::new());
    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for i in 0..4 {
        let shaper = Arc::clone(&shaper);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || -> FontState {
            let font = if i % 2 == 0 {
                INTER_FONT_TTF.to_vec()
            } else {
                JETBRAINS_MONO_FONT_TTF.to_vec()
            };
            barrier.wait();
            assert!(!shaper.try_load_font_bytes(font).unwrap().is_empty());
            shaper.font_state().unwrap()
        }));
    }
    let observed: Vec<FontState> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(observed.iter().all(|s| s.generation >= 1));
    let final_state = shaper.font_state().unwrap();
    assert_eq!(final_state.generation, 4);
}

#[test]
fn a_font_loaded_late_counts_like_one_loaded_first() {
    let style = |family: &str| {
        let mut style = crate::ir::TextStyle::default();
        style.font.family = family.to_owned();
        style
    };
    let height = |shaper: &CosmicTextShaper, family: &str| {
        shaper
            .state
            .lock()
            .unwrap()
            .natural_line_height(&style(family))
    };
    let new = || CosmicTextShaper::from_font_bytes_only(vec![INTER_FONT_TTF.to_vec()]);
    let (late, first) = (new(), new());
    let before = height(&late, "JetBrains Mono");
    for shaper in [&late, &first] {
        shaper
            .try_load_font_bytes(JETBRAINS_MONO_FONT_TTF.to_vec())
            .unwrap();
    }
    assert_eq!(late.font_state().unwrap(), first.font_state().unwrap());
    let after = height(&late, "JetBrains Mono");
    assert_eq!(after, height(&first, "JetBrains Mono"));
    assert_ne!(
        after, before,
        "the fonts must differ, or this shows nothing"
    );
}

#[test]
fn runtime_loaded_monospace_face_refreshes_monospace_index_and_keeps_face_ids() {
    use crate::traits::TextShaper as _;

    let shaper = CosmicTextShaper::from_font_bytes_only(vec![INTER_FONT_TTF.to_vec()]);
    let inter_ids: Vec<(String, cosmic_text::fontdb::ID)> = {
        let state = shaper.state.lock().unwrap();
        state
            .db_id_by_face_id
            .iter()
            .map(|(k, &v)| (k.clone(), v))
            .collect()
    };
    assert!(!inter_ids.is_empty());

    let mono_face_ids = shaper
        .try_load_font_bytes(JETBRAINS_MONO_FONT_TTF.to_vec())
        .unwrap();
    assert!(!mono_face_ids.is_empty());

    {
        let state = shaper.state.lock().unwrap();
        assert_eq!(state.font_system.locale(), "en-US");
        for (face_id, db_id) in &inter_ids {
            assert_eq!(state.db_id_by_face_id.get(face_id), Some(db_id));
            assert!(state.faces_by_db_id.contains_key(db_id));
        }
        for face_id in &mono_face_ids {
            let db_id = *state
                .db_id_by_face_id
                .get(face_id)
                .expect("runtime face registered");
            let face_info = state.font_system.db().face(db_id).expect("face in db");
            assert!(face_info.monospaced, "JetBrains Mono must be monospaced");
            assert!(
                state.font_system.is_monospace(db_id),
                "FontSystem monospace index must include runtime-loaded monospace face {face_id}"
            );
        }
    }

    for (face_id, _) in &inter_ids {
        assert!(shaper.font_face(face_id).is_some(), "kept {face_id}");
    }
    for face_id in &mono_face_ids {
        assert!(shaper.font_face(face_id).is_some(), "loaded {face_id}");
    }
}
