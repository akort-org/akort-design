use super::super::super::pipelines::{DELTA_FORMAT, SUM_FORMAT};
use super::*;
use crate::error::DesignError;

#[test]
fn single_sample_passes_run_on_fallback_bindings() {
    on_gpu("single_sample_passes", |rig, p| {
        for (family, pipeline, format) in [
            (BLUR, &p.blur_rgba_1x, COLOR_FORMAT),
            (BLUR, &p.blur_alpha_1x, COVERAGE_FORMAT),
            (BLUR, &p.blur_covered_1x, SUM_FORMAT),
            (BLUR, &p.blur_passthrough_delta_h_1x, DELTA_FORMAT),
            (BLUR, &p.blur_passthrough_delta_v_1x, COLOR_FORMAT),
            (BLUR, &p.blur_downsample_2x_rgba, COLOR_FORMAT),
            (BLUR, &p.blur_downsample_2x_alpha, COVERAGE_FORMAT),
            (BLUR, &p.blur_upsample_linear_rgba, COLOR_FORMAT),
            (BLUR, &p.blur_upsample_linear_alpha, COVERAGE_FORMAT),
            (MORPH, &p.morph_dilate_h, COVERAGE_FORMAT),
            (MORPH, &p.morph_dilate_v, COVERAGE_FORMAT),
            (MORPH, &p.morph_erode_h, COVERAGE_FORMAT),
            (MORPH, &p.morph_erode_v, COVERAGE_FORMAT),
            (COMPOSITE, &p.layer_over_1x, COLOR_FORMAT),
            (COMPOSITE, &p.divide_coverage_1x, COLOR_FORMAT),
            (COMPOSITE, &p.mask_subtract_r8_1x, COVERAGE_FORMAT),
            (COMPOSITE, &p.shadow_tint_knockout_1x, COLOR_FORMAT),
            (COMPOSITE, &p.shadow_tint_knockout_replace_1x, COLOR_FORMAT),
            (COMPOSITE, &p.resolve_msaa_rgba_1x, COLOR_FORMAT),
            (COMPOSITE, &p.resolve_msaa_r8_1x, COVERAGE_FORMAT),
            (COMPOSITE, &p.present_rgba8_1x, COLOR_FORMAT),
        ] {
            rig.pass(format, 1, &[], |draws| draws.post(family, pipeline));
        }
        let present = |format| p.create_present_pipeline(&rig.ctx.device, format);
        checked(&rig.ctx, "present", || {
            present(TextureFormat::Bgra8Unorm).unwrap();
            present(TextureFormat::Rgba8Unorm).unwrap();
        });
        let srgb = present(TextureFormat::Bgra8UnormSrgb);
        assert!(matches!(srgb, Err(DesignError::UnsupportedFeature(_))));
    });
}

#[test]
fn stencil_covers_follow_the_fill_rule_and_reset_the_stencil() {
    on_gpu("stencil_covers", |rig, p| {
        let cover = &p.cover_direct_stencil_4x.unclipped;
        let fill = |fan: &RenderPipeline, inner: u32| {
            let pixels = rig.color(&[], |draws| {
                draws.fan(fan, BIG, 1);
                draws.fan(fan, inner, 1);
                draws.cover(cover, PAINT_RED);
                draws.cover(cover, PAINT_GREEN);
            });
            pixels.probes()
        };
        let hole = [CLEAR, RED, RED, CLEAR];
        assert_eq!(fill(&p.stencil_nonzero_4x, SMALL), [CLEAR, RED, RED, RED]);
        assert_eq!(fill(&p.stencil_nonzero_4x, SMALL_REVERSED), hole);
        assert_eq!(fill(&p.stencil_evenodd_4x, SMALL), hole);
        assert_eq!(fill(&p.stencil_evenodd_4x, SMALL_REVERSED), hole);
    });
}

#[test]
fn depth_clips_nest_and_leave_a_clean_stencil() {
    on_gpu("depth_clips", |rig, p| {
        let (white, below) = (rig.solid(1, [1.0; 4]), rig.solid(MSAA_SAMPLES, [0.0; 4]));
        let inputs = &[TexB(&white), Msaa(&below)];
        let fan = &p.stencil_nonzero_4x;
        let cover = &p.cover_direct_stencil_4x;
        let (normal, inverted) = (&p.depth_clip_normal_8bit_4x, &p.depth_clip_inverted_8bit_4x);
        let push = |draws: &mut Draws<'_>, clips: &[(u32, &RenderPipeline)]| {
            for &(shape, clip) in clips {
                draws.fan(fan, shape, 1);
                draws.mark(clip);
            }
        };
        let clipped = |clips: &[(u32, &RenderPipeline)]| {
            let filled = rig.color(inputs, |draws| {
                push(draws, clips);
                draws.cover(cover.select(false), PAINT_GREEN);
                draws.fan(fan, FULL, 1);
                draws.cover(cover.select(true), PAINT_RED);
                draws.cover(cover.select(false), PAINT_GREEN);
            });
            let masked = rig.color(inputs, |draws| {
                push(draws, clips);
                draws.cover(&p.cover_blend_quad_4x.clipped, PAINT_RED);
            });
            assert_eq!(filled, masked);
            filled.probes()
        };
        assert_eq!(clipped(&[]), [RED; 4]);
        assert_eq!(clipped(&[(LEFT, normal)]), [RED, RED, CLEAR, CLEAR]);
        assert_eq!(clipped(&[(LEFT, inverted)]), [CLEAR, CLEAR, RED, RED]);
        assert_eq!(
            clipped(&[(LEFT, normal), (BIG, normal)]),
            [CLEAR, RED, CLEAR, CLEAR]
        );
        assert_eq!(
            clipped(&[(BIG, normal), (SMALL, inverted)]),
            [CLEAR, RED, RED, CLEAR]
        );
    });
}

#[test]
fn high_winding_routes_survive_counts_that_wrap_the_stencil() {
    on_gpu("high_winding_routes", |rig, p| {
        let inside = [CLEAR, RED, RED, RED];
        let outside = [RED, CLEAR, CLEAR, CLEAR];

        let wrapped = rig.color(&[], |draws| {
            draws.fan(&p.stencil_nonzero_4x, BIG, 256);
            draws.cover(&p.cover_direct_stencil_4x.unclipped, PAINT_RED);
        });
        assert_eq!(wrapped.probes(), [CLEAR; 4], "256 turns must wrap to 0");

        let (white, below) = (rig.solid(1, [1.0; 4]), rig.solid(MSAA_SAMPLES, [0.0; 4]));
        for winding in [
            rig.winding(&[(BIG, 256)]),
            rig.winding(&[(BIG_REVERSED, 2048)]),
            rig.carried_winding(&[(BIG, 1024); 3]),
            rig.carried_winding(&[(BIG, 1024), (BIG_REVERSED, 1023)]),
        ] {
            let inputs = &[Winding(&winding), TexB(&white), Msaa(&below)];
            let covered = rig.color(inputs, |draws| {
                draws.cover(&p.cover_direct_hw_4x.unclipped, PAINT_RED);
            });
            assert_eq!(covered.probes(), inside);
            let via_stencil = rig.color(inputs, |draws| {
                draws.mark(&p.high_winding_to_stencil_4x);
                draws.cover(&p.cover_direct_stencil_4x.unclipped, PAINT_RED);
            });
            assert_eq!(via_stencil, covered);
            for (clip, expected) in [
                (&p.depth_clip_normal_hw_4x, inside),
                (&p.depth_clip_inverted_hw_4x, outside),
            ] {
                let clipped = rig.color(inputs, |draws| {
                    draws.mark(clip);
                    draws.cover(&p.cover_blend_quad_4x.clipped, PAINT_RED);
                });
                assert_eq!(clipped.probes(), expected);
            }
        }

        // Opposite turns must cancel exactly, within one accumulator and across carried chunks.
        for (cancelled, expected) in [
            (
                rig.winding(&[(BIG, 200), (SMALL_REVERSED, 200)]),
                [CLEAR, RED, RED, CLEAR],
            ),
            (
                rig.carried_winding(&[(BIG, 1024), (BIG_REVERSED, 1024)]),
                [CLEAR; 4],
            ),
        ] {
            let covered = rig.color(&[Winding(&cancelled)], |draws| {
                draws.cover(&p.cover_direct_hw_4x.unclipped, PAINT_RED);
            });
            assert_eq!(covered.probes(), expected);
        }
    });
}

#[test]
fn advanced_blends_write_the_full_composite_once() {
    on_gpu("advanced_blends", |rig, p| {
        let backdrop = [0.2, 0.4, 0.8, 1.0];
        // (51, 102, 204) * (1.0, 0.6, 0.2)
        let product = [51_u8, 61, 41, 255];
        let assert_product = |name: &str, actual: [u8; 4]| {
            let close = actual.iter().zip(product).all(|(a, b)| a.abs_diff(b) <= 1);
            assert!(close, "{name}: {actual:?} != {product:?}");
        };
        let msaa = rig.solid(MSAA_SAMPLES, backdrop);
        let white = rig.solid(1, [1.0; 4]);
        let winding = rig.winding(&[(BIG, 200)]);
        let inputs = &[Winding(&winding), TexB(&white), Msaa(&msaa)];
        let stencil = rig.color(inputs, |draws| {
            draws.fan(&p.stencil_nonzero_4x, BIG, 1);
            draws.cover(&p.cover_blend_stencil_4x.unclipped, PAINT_MULTIPLY);
        });
        let hw = rig.color(inputs, |draws| {
            draws.cover(&p.cover_blend_hw_4x.unclipped, PAINT_MULTIPLY);
        });
        let mask = rig.color(inputs, |draws| {
            draws.fan(&p.stencil_nonzero_4x, BIG, 1);
            draws.mark(&p.depth_clip_normal_8bit_4x);
            draws.cover(&p.cover_blend_quad_4x.clipped, PAINT_MULTIPLY);
        });
        for (name, pixels) in [("stencil", stencil), ("hw", hw), ("mask", mask)] {
            assert_eq!(pixels.at(0, 0), CLEAR, "{name}");
            assert_product(name, pixels.at(8, 8));
        }

        let layer = rig.solid(1, [1.0, 0.6, 0.2, 1.0]);
        let destination = rig.solid(1, backdrop);
        let inputs = &[TexA(&layer), TexB(&destination)];
        let layer = rig.pass(COLOR_FORMAT, 1, inputs, |draws| {
            draws.cover(&p.composite_blend_1x, PAINT_MULTIPLY);
        });
        assert_product("layer", rig.read(&layer).at(8, 8));
    });
}

#[test]
fn leaves_give_masks_that_a_cover_reads_like_a_winding() {
    on_gpu("leaves_give_masks", |rig, p| {
        let ring = rig.pass(COVERAGE_FORMAT, MSAA_SAMPLES, &[], |draws| {
            draws.fan(&p.stencil_evenodd_r8_4x, BIG, 1);
            draws.fan(&p.stencil_evenodd_r8_4x, SMALL, 1);
            draws.cover(&p.boolean_leaf_r8_4x, PAINT_WHITE);
        });
        let winding = rig.winding(&[(BIG, 256), (SMALL_REVERSED, 256)]);
        let float_ring = rig.pass(
            COVERAGE_FORMAT,
            MSAA_SAMPLES,
            &[Winding(&winding)],
            |draws| draws.cover(&p.boolean_leaf_hw_r8_4x, PAINT_WHITE),
        );
        let below = rig.solid(MSAA_SAMPLES, [0.0; 4]);
        for mask in [&ring, &float_ring] {
            let inputs = &[Winding(mask), Msaa(&below)];
            for cover in [&p.cover_blend_hw_4x, &p.cover_direct_hw_4x] {
                let pixels = rig.color(inputs, |draws| {
                    draws.cover(&cover.unclipped, PAINT_RED);
                });
                assert_eq!(pixels.probes(), [CLEAR, RED, RED, CLEAR]);
            }
        }

        let resolve = |mask| rig.resolve(&p.resolve_msaa_r8_1x, COVERAGE_FORMAT, mask);
        let (big, hole) = (rig.solid(1, [1.0; 4]), resolve(&ring));
        let inputs = &[TexA(&big), TexB(&hole)];
        let rest = rig.pass(COVERAGE_FORMAT, 1, inputs, |draws| {
            draws.post(COMPOSITE, &p.mask_subtract_r8_1x);
        });
        let inputs = &[TexA(&rest), TexB(&rest)];
        let rest = rig.pass(COLOR_FORMAT, 1, inputs, |draws| {
            draws.post(COMPOSITE, &p.present_rgba8_1x);
        });
        let red = rig.read(&rest).probes().map(|[red, ..]| red);
        assert_eq!(red, [255, 0, 0, 255]);
    });
}

#[test]
fn background_and_passthrough_blurs_reach_their_targets() {
    on_gpu("background_and_passthrough_blurs", |rig, p| {
        let green = rig.solid(1, [0.0, 1.0, 0.0, 1.0]);
        let backdrop = rig.solid(MSAA_SAMPLES, [1.0, 0.0, 0.0, 1.0]);
        let winding = rig.winding(&[(BIG, 256)]);
        let inputs = &[Winding(&winding), TexA(&green), Msaa(&backdrop)];
        let inside = [CLEAR, GREEN, GREEN, GREEN];
        let stencil = rig.color(inputs, |draws| {
            draws.fan(&p.stencil_nonzero_4x, BIG, 1);
            draws.post(COMPOSITE, &p.bg_blur_lerp_msaa_4x.unclipped);
        });
        assert_eq!(stencil.probes(), inside);
        let high_winding = rig.color(inputs, |draws| {
            draws.mark(&p.high_winding_to_stencil_4x);
            draws.post(COMPOSITE, &p.bg_blur_lerp_msaa_4x.unclipped);
        });
        assert_eq!(high_winding, stencil);
        let clip_only = rig.color(inputs, |draws| {
            draws.mark(&p.depth_clip_normal_hw_4x);
            draws.post(COMPOSITE, &p.bg_blur_lerp_full_4x.clipped);
        });
        assert_eq!(clip_only, stencil);

        // With a unit kernel, destination + (layer - destination) must return the layer exactly.
        let layer = rig.solid(1, [0.2, 0.0, 0.4, 0.8]);
        let destination = rig.solid(1, [0.6, 0.8, 0.0, 1.0]);
        let inputs = &[TexA(&layer), TexB(&destination)];
        let delta = rig.pass(DELTA_FORMAT, 1, inputs, |draws| {
            draws.post(BLUR, &p.blur_passthrough_delta_h_1x);
        });
        let inputs = &[Delta(&delta), TexB(&destination)];
        let restored = rig.pass(COLOR_FORMAT, 1, inputs, |draws| {
            draws.post(BLUR, &p.blur_passthrough_delta_v_1x);
        });
        assert_eq!(rig.read(&restored), rig.read(&layer));
        assert_eq!(rig.read(&layer).at(8, 8), [51, 0, 102, 204]);
    });
}
