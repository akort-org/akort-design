use akort_design::engine::DesignEngine;
use akort_design::raster::RenderBackend::Cpu;

use crate::token_alpha_fixtures::*;

#[test]
fn a_linear_gradient_of_a_faded_token_has_exact_pixels_in_both_modes_and_paths() {
    let twins = [literal_gradients(0), literal_gradients(1)];
    let files = [
        ("g.akd", gradients()),
        ("l0.akd", twins[0].clone()),
        ("l1.akd", twins[1].clone()),
    ];
    let dir = workspace(&files.each_ref().map(|(name, text)| (*name, text.as_str())));
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let mut by_mode = Vec::new();
    for (index, mode) in MODES.iter().enumerate() {
        let req = request(mode, Cpu);
        let cached = render(&engine, "g.akd", Some("root"), &req, false)
            .output
            .image;
        let direct = render(&engine, "g.akd", Some("root"), &req, true)
            .output
            .image;
        assert_linear(mode, &cached, index);
        assert_linear(mode, &direct, index);
        assert!(cached == direct, "{mode}: cached and --direct differ");
        let twin = format!("l{index}.akd");
        let literal = render(&engine, &twin, Some("root"), &req, true)
            .output
            .image;
        assert!(
            cached == literal,
            "{mode}: differs from the literal colours"
        );
        by_mode.push(cached);
    }
    // Radial, angular and diamond: each box changes with the mode, and dark shows no light colour.
    for y in [30, 50, 70] {
        let differs = (0..100).any(|x| rgba(&by_mode[0], x, y) != rgba(&by_mode[1], x, y));
        assert!(differs, "row {y} is the same in light and dark");
    }
}

#[test]
fn every_place_that_takes_a_colour_has_exact_pixels_in_both_modes_and_paths() {
    let dir = workspace(&[("p.akd", &paints())]);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    for (index, mode) in MODES.iter().enumerate() {
        let req = request(mode, Cpu);
        let cached = render(&engine, "p.akd", Some("root"), &req, false).output;
        let direct = render(&engine, "p.akd", Some("root"), &req, true).output;
        assert_paints(&format!("{mode} cached"), &cached.image, index);
        assert_paints(&format!("{mode} direct"), &direct.image, index);
        assert!(
            cached.image == direct.image,
            "{mode}: cached and --direct differ"
        );
    }
}

fn page(bg: &str) -> String {
    format!(
        r##"design "B" version=1 {{
  tokens "Theme" modes=[light, dark] default=light {{
    color bg = #c8c8c8 dark=#282828
  }}
  page "Home" id="home" bg={bg} {{
    rect "a" id="a" w=10 h=10 fill=#ff00ff
    rect "b" id="b" x=30 y=30 w=10 h=10 fill=#ff00ff
  }}
}}
"##
    )
}

#[test]
fn a_page_background_token_is_the_only_token_of_a_document() {
    // At 50% the alpha is 127.5 of 255, so either neighbour is right; 100% and 20% are exact.
    for (bg, alpha, slack) in [("$bg", 255, 0), ("$bg/20%", 51, 0), ("$bg/50%", 127, 1)] {
        let dir = workspace(&[("b.akd", &page(bg))]);
        let engine = DesignEngine::new(dir.path()).expect("engine");
        for (mode, grey) in MODES.into_iter().zip([200_u8, 40]) {
            for direct in [false, true] {
                let req = request(mode, Cpu);
                let image = render(&engine, "b.akd", None, &req, direct).output.image;
                let got = rgba(&image, 20, 20);
                let want = [grey, grey, grey, alpha];
                let near = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= slack);
                assert!(
                    near,
                    "{bg} {mode} direct={direct}: got {got:?}, want {want:?}"
                );
                assert_eq!(rgba(&image, 5, 5), [255, 0, 255, 255]);
            }
        }
    }
}
