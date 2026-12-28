//! Research probe (test-only, not in product) evaluating SPEC chain and WGSL `sin` on the local RTX 4090.

use akort_design::raster::exact::noise_field::{
    ReferenceSineVariant, fma_cpu_f32, reference_sine, seed_layer_params,
};
use akort_design::raster::gpu::device::GpuContext;

use super::require_gpu_or_skip;

const SPEC_PROBE_WGSL: &str = r#"
struct InItem {
    s: u32,
    k: u32,
    mode: u32,
    _pad: u32,
}

struct OutItem {
    h: f32,
    h1: f32,
    h2: f32,
    w: f32,
    sin0_bits: u32,
    sin1_bits: u32,
    sin2_bits: u32,
    theta0_bits: u32,
}

@group(0) @binding(0) var<storage, read> inputs: array<InItem>;
@group(0) @binding(1) var<storage, read_write> outputs: array<OutItem>;

fn barrier_f32(x: f32, zero_flag: u32) -> f32 {
    return select(x, 0.0, zero_flag != 0u);
}

fn mul_add_mode(a: f32, b: f32, c: f32, mode: u32, zf: u32) -> f32 {
    if mode == 0u {
        return fma(a, b, c);
    }
    if mode == 1u {
        return a * b + c;
    }
    let p = barrier_f32(a * b, zf);
    return barrier_f32(p + c, zf);
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if idx >= arrayLength(&inputs) {
        return;
    }
    let item = inputs[idx];
    let zf = select(0u, 1u, item.mode == 999u);
    let sf = f32(item.s);
    let kf = f32(item.k);
    let gk = barrier_f32(barrier_f32(kf * 57.123, zf) + 12.345, zf);
    let theta0 = mul_add_mode(sf, 91.3458, gk, item.mode, zf);
    let sin0 = sin(theta0);
    let h = fract(sin0 * 43758.5453);
    let h_plus_1 = barrier_f32(h + 2.6457, zf);
    let theta1 = mul_add_mode(h_plus_1, 91.3458, 12.345, item.mode, zf);
    let sin1 = sin(theta1);
    let h1 = fract(sin1 * 43758.5453);
    let h_plus_2 = barrier_f32(h + 3.6055, zf);
    let theta2 = mul_add_mode(h_plus_2, 91.3458, 12.345, item.mode, zf);
    let sin2 = sin(theta2);
    let h2 = fract(sin2 * 43758.5453);
    let w = 0.61803 * h;
    outputs[idx] = OutItem(
        h,
        h1,
        h2,
        w,
        bitcast<u32>(sin0),
        bitcast<u32>(sin1),
        bitcast<u32>(sin2),
        bitcast<u32>(theta0),
    );
}
"#;

const SIN_SCAN_WGSL: &str = r#"
@group(0) @binding(0) var<storage, read> xs: array<f32>;
@group(0) @binding(1) var<storage, read_write> ys: array<u32>;

@compute @workgroup_size(256)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if idx >= arrayLength(&xs) {
        return;
    }
    ys[idx] = bitcast<u32>(sin(xs[idx]));
}
"#;

fn run_compute(
    ctx: &GpuContext,
    wgsl: &str,
    input_bytes: &[u8],
    out_bytes: usize,
    count: u32,
    wg: u32,
) -> Vec<u8> {
    let device = &ctx.device;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("rtx4090_probe"),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None,
        layout: Some(&pl),
        module: &module,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let in_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: input_bytes.len() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    ctx.queue.write_buffer(&in_buf, 0, input_bytes);
    let out_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: out_bytes as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let read_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: out_bytes as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: in_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: out_buf.as_entire_binding(),
            },
        ],
    });
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(&pipe);
        pass.set_bind_group(0, &bg, &[]);
        pass.dispatch_workgroups(count.div_ceil(wg), 1, 1);
    }
    enc.copy_buffer_to_buffer(&out_buf, 0, &read_buf, 0, out_bytes as u64);
    ctx.queue.submit(Some(enc.finish()));
    let slice = read_buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let _ = device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
    rx.recv().unwrap().unwrap();
    let data = slice.get_mapped_range().unwrap().to_vec();
    read_buf.unmap();
    data
}

#[test]
#[ignore = "research probe running driver sin on local RTX 4090"]
fn rtx4090_spec_chain_and_driver_sin_probe() {
    if !require_gpu_or_skip("rtx4090_spec_chain_and_driver_sin_probe") {
        return;
    }
    let ctx = GpuContext::new_headless_blocking().unwrap();
    println!(
        "ADAPTER: {} ({:?})",
        ctx.adapter_info.name, ctx.adapter_info.backend
    );

    let seeds: Vec<u32> = (0..=5).chain(100..=103).chain([2133]).collect();
    let mut in_bytes = Vec::new();
    let mut meta = Vec::new();
    for mode in 0..3_u32 {
        for &s in &seeds {
            for k in 0..3_u32 {
                in_bytes.extend_from_slice(&s.to_le_bytes());
                in_bytes.extend_from_slice(&k.to_le_bytes());
                in_bytes.extend_from_slice(&mode.to_le_bytes());
                in_bytes.extend_from_slice(&0_u32.to_le_bytes());
                meta.push((mode, s, k));
            }
        }
    }
    let raw = run_compute(
        &ctx,
        SPEC_PROBE_WGSL,
        &in_bytes,
        meta.len() * 32,
        meta.len() as u32,
        64,
    );
    let mode_names = ["FMA", "PLAIN", "UNFUSED"];
    for (idx, &(mode, s, k)) in meta.iter().enumerate() {
        let off = idx * 32;
        let rd_f = |o| f32::from_le_bytes(raw[off + o..off + o + 4].try_into().unwrap());
        let rd_u = |o| u32::from_le_bytes(raw[off + o..off + o + 4].try_into().unwrap());
        let (h, h1, h2, w) = (rd_f(0), rd_f(4), rd_f(8), rd_f(12));
        let (s0, s1, s2, th0) = (rd_u(16), rd_u(20), rd_u(24), rd_u(28));
        if mode == 0 || (mode == 2 && s <= 4) {
            let a = seed_layer_params(u64::from(s), k, ReferenceSineVariant::OneStepCycleReduction);
            let b = seed_layer_params(u64::from(s), k, ReferenceSineVariant::Exact);
            let s0_a = reference_sine(
                f32::from_bits(th0),
                ReferenceSineVariant::OneStepCycleReduction,
            )
            .to_bits();
            let s0_b = reference_sine(f32::from_bits(th0), ReferenceSineVariant::Exact).to_bits();
            println!(
                "{:7} S={:4} k={} | H={:.6} h1={:.6} h2={:.6} W={:.5} | d_sin0_A={:+4} d_sin0_B={:+4} | A=({:.4},{:.4}) B=({:.4},{:.4}) | s0={:08x} s1={:08x} s2={:08x}",
                mode_names[mode as usize],
                s,
                k,
                h,
                h1,
                h2,
                w,
                (s0 as i64) - (s0_a as i64),
                (s0 as i64) - (s0_b as i64),
                a.h1,
                a.h2,
                b.h1,
                b.h2,
                s0,
                s1,
                s2,
            );
        }
    }

    // Compare mode 0 (FMA) vs mode 1 (PLAIN) vs mode 2 (UNFUSED).
    let n_per_mode = seeds.len() * 3;
    let diff_0_1 = (0..n_per_mode)
        .filter(|&i| {
            raw[i * 32..i * 32 + 16] != raw[(n_per_mode + i) * 32..(n_per_mode + i) * 32 + 16]
        })
        .count();
    let diff_0_2 = (0..n_per_mode)
        .filter(|&i| {
            raw[i * 32..i * 32 + 16]
                != raw[(2 * n_per_mode + i) * 32..(2 * n_per_mode + i) * 32 + 16]
        })
        .count();
    println!(
        "MODE DIFFS (out of {n_per_mode}): FMA vs PLAIN = {diff_0_1}, FMA vs UNFUSED = {diff_0_2}"
    );

    // Test exact CPU-controlled theta evaluation orders against RTX 4090's pure sin(x) (no compiler fusion!).
    let gpu_sin_batch = |xs: &[f32]| -> Vec<f32> {
        let bytes: Vec<u8> = xs.iter().flat_map(|v| v.to_le_bytes()).collect();
        let out = run_compute(
            &ctx,
            SIN_SCAN_WGSL,
            &bytes,
            xs.len() * 4,
            xs.len() as u32,
            256,
        );
        out.as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect()
    };
    let s24: Vec<(u32, u32)> = [0_u32, 1, 2, 3, 4, 100, 101, 102]
        .into_iter()
        .flat_map(|s| (0..3_u32).map(move |k| (s, k)))
        .collect();
    let eval_order = |name: &str, fma_t0: u32, fma_t12: bool| {
        let mut t0s = Vec::with_capacity(s24.len());
        for &(s, k) in &s24 {
            let sf = s as f32;
            let kf = k as f32;
            let t0 = match fma_t0 {
                0 => fma_cpu_f32(sf, 91.3458, kf * 57.123 + 12.345),
                1 => (sf * 91.3458 + kf * 57.123) + 12.345,
                2 => fma_cpu_f32(sf, 91.3458, kf * 57.123) + 12.345,
                3 => fma_cpu_f32(kf, 57.123, sf * 91.3458) + 12.345,
                4 => sf * 91.3458 + (kf * 57.123 + 12.345),
                _ => unreachable!(),
            };
            t0s.push(t0);
        }
        let s0s = gpu_sin_batch(&t0s);
        let hs: Vec<f32> = s0s
            .iter()
            .map(|&sv| {
                let p = sv * 43_758.547_f32;
                p - p.floor()
            })
            .collect();
        let mut t12s = Vec::with_capacity(s24.len() * 2);
        for &h in &hs {
            let a1 = h + 2.6457_f32;
            let a2 = h + 3.6055_f32;
            if fma_t12 {
                t12s.push(fma_cpu_f32(a1, 91.3458, 12.345));
                t12s.push(fma_cpu_f32(a2, 91.3458, 12.345));
            } else {
                t12s.push(a1 * 91.3458 + 12.345);
                t12s.push(a2 * 91.3458 + 12.345);
            }
        }
        let s12s = gpu_sin_batch(&t12s);
        println!("ORDER_BEGIN {name}");
        for (i, &(s, k)) in s24.iter().enumerate() {
            let p1 = s12s[2 * i] * 43_758.547_f32;
            let h1 = p1 - p1.floor();
            let p2 = s12s[2 * i + 1] * 43_758.547_f32;
            let h2 = p2 - p2.floor();
            println!("  O {name} {s} {k} {:.9} {:.9} {:.9}", hs[i], h1, h2);
        }
    };
    eval_order("SPEC_FMA", 0, true);
    eval_order("ADD_LR_NOFMA", 1, false);
    eval_order("ADD_LR_FMA12", 1, true);
    eval_order("DOT_FMA_S_NOFMA12", 2, false);
    eval_order("DOT_FMA_S_FMA12", 2, true);
    eval_order("DOT_FMA_K_NOFMA12", 3, false);
    eval_order("DOT_FMA_K_FMA12", 3, true);
    eval_order("NOFMA_GK", 4, false);

    // Scan RTX 4090 driver sin(x) across [0, pi/2] (65536 steps) and large SPEC theta values.
    let mut xs: Vec<f32> = (0..65536_u32)
        .map(|i| (i as f64 * std::f64::consts::FRAC_PI_2 / 65536.0) as f32)
        .collect();
    let large_start = xs.len();
    for &s in &[0_u32, 1, 2, 3, 4, 100, 101, 102, 2133, 50000, 500000] {
        for k in 0..3_u32 {
            let gk = (k as f32) * 57.123_f32 + 12.345_f32;
            xs.push(fma_cpu_f32(s as f32, 91.3458, gk));
        }
    }
    let xs_bytes: Vec<u8> = xs.iter().flat_map(|v| v.to_le_bytes()).collect();
    let ys_bytes = run_compute(
        &ctx,
        SIN_SCAN_WGSL,
        &xs_bytes,
        xs.len() * 4,
        xs.len() as u32,
        256,
    );
    let ys: Vec<f32> = ys_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();

    let mut max_abs_err = 0.0_f64;
    let mut max_ulp_err = 0_i64;
    let mut ulp_hist = std::collections::BTreeMap::<i64, usize>::new();
    for i in 0..large_start {
        let exact = f64::from(xs[i]).sin();
        let exact_f32 = exact as f32;
        let err = (f64::from(ys[i]) - exact).abs();
        max_abs_err = max_abs_err.max(err);
        let ulp = (ys[i].to_bits() as i64) - (exact_f32.to_bits() as i64);
        max_ulp_err = max_ulp_err.max(ulp.abs());
        *ulp_hist.entry(ulp).or_insert(0) += 1;
    }
    println!(
        "\nRTX 4090 WGSL sin(x) on [0, pi/2] (65536 pts): max_abs_err={:.3e} ({:.2} * 2^-24), max_ulp={}",
        max_abs_err,
        max_abs_err * (1u64 << 24) as f64,
        max_ulp_err
    );
    println!(
        "ULP histogram (top buckets): {:?}",
        ulp_hist.iter().take(20).collect::<Vec<_>>()
    );
    println!(
        "\nLARGE ARGUMENT RANGE REDUCTION CHECK (RTX 4090 sin vs Exact vs OneStep 0x3e22f983):"
    );
    for i in large_start..xs.len() {
        let x = xs[i];
        let gpu = ys[i];
        let a = reference_sine(x, ReferenceSineVariant::OneStepCycleReduction);
        let b = reference_sine(x, ReferenceSineVariant::Exact);
        println!(
            "  x={:12.4} | gpu={:+.8} | d_vs_A={:+.3e} ({:+4} ulp) | d_vs_B={:+.3e} ({:+4} ulp)",
            x,
            gpu,
            f64::from(gpu) - f64::from(a),
            (gpu.to_bits() as i64) - (a.to_bits() as i64),
            f64::from(gpu) - f64::from(b),
            (gpu.to_bits() as i64) - (b.to_bits() as i64),
        );
    }
}

#[test]
#[ignore = "research probe scanning RTX 4090 MUFU.SIN table and range reduction"]
fn rtx4090_scan_mufu_sin_structure() {
    if !require_gpu_or_skip("rtx4090_scan_mufu_sin_structure") {
        return;
    }
    let ctx = GpuContext::new_headless_blocking().unwrap();
    let gpu_sin_batch = |xs: &[f32]| -> Vec<f32> {
        let bytes: Vec<u8> = xs.iter().flat_map(|v| v.to_le_bytes()).collect();
        let out = run_compute(
            &ctx,
            SIN_SCAN_WGSL,
            &bytes,
            xs.len() * 4,
            xs.len() as u32,
            256,
        );
        out.as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect()
    };

    // 1. Verify exact FMUL.RZ(x, 0x3e22f983) -> u invariance across 4096 random/spaced x in [-1e6, 1e6].
    let inv_tau = f32::from_bits(0x3e22_f983);
    let mul_rz = |x: f32| -> f32 {
        let p = f64::from(x) * f64::from(inv_tau);
        let pf = p as f32;
        if f64::from(pf).abs() > p.abs() {
            f32::from_bits(pf.to_bits() - 1)
        } else {
            pf
        }
    };
    let mut test_xs = Vec::new();
    for s in 0..2000_u32 {
        let x = fma_cpu_f32(s as f32, 91.3458, 12.345);
        test_xs.push(x);
        test_xs.push(-x);
    }
    let test_ys = gpu_sin_batch(&test_xs);
    // Check negative symmetry sin(-x) == -sin(x) bit-for-bit!
    let neg_sym_diffs = (0..2000)
        .filter(|&i| test_ys[2 * i].to_bits() != (-test_ys[2 * i + 1]).to_bits())
        .count();
    let mut max_rz_err = 0.0_f64;
    let mut gt_5e7 = 0_usize;
    for (&x, &y) in test_xs.iter().zip(&test_ys) {
        let t = mul_rz(x);
        let u = f64::from(t) - f64::from(t).floor();
        let err = (f64::from(y) - (std::f64::consts::TAU * u).sin()).abs();
        max_rz_err = max_rz_err.max(err);
        if err > 5.0e-7 {
            gt_5e7 += 1;
        }
    }
    println!(
        "4000 large x in [-1.8e5, 1.8e5]: sin(-x)==-sin(x) diffs={neg_sym_diffs}/2000 | RZ(x*0x3e22f983) max_err={max_rz_err:.3e} ({:.2}*2^-24), >5e-7={gt_5e7}",
        max_rz_err * (1u64 << 24) as f64
    );
    assert_eq!(neg_sym_diffs, 0, "RTX 4090 sin must be odd bit-for-bit");
    assert_eq!(gt_5e7, 0, "RZ(x*0x3e22f983) must predict all 4000 values");
}

#[test]
#[ignore = "exhaustive verification of portable mufu_sin_rtx4090 against all 2^23 reduced values on local RTX 4090"]
fn rtx4090_verify_all_2_23_reduced_values_and_quadrants() {
    use akort_design::raster::exact::noise_field::rtx4090_sin::{
        mufu_sin_rtx4090, mul_rz_f32_nonneg,
    };

    if !require_gpu_or_skip("rtx4090_verify_all_2_23_reduced_values_and_quadrants") {
        return;
    }
    let ctx = GpuContext::new_headless_blocking().unwrap();
    let gpu_sin_batch = |xs: &[f32]| -> Vec<f32> {
        let bytes: Vec<u8> = xs.iter().flat_map(|v| v.to_le_bytes()).collect();
        let out = run_compute(
            &ctx,
            SIN_SCAN_WGSL,
            &bytes,
            xs.len() * 4,
            xs.len() as u32,
            256,
        );
        out.as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect()
    };

    // 1. Test every reachable reduced phase in 0..2^23 (proving each phase reached and bracketing any unreachable in f32).
    let inv_tau = f32::from_bits(0x3e22_f983);
    let inv_tau_f64 = f64::from(inv_tau);
    let u25_of = |xc: f32| -> u32 {
        let u = mul_rz_f32_nonneg(xc, inv_tau);
        let frac = f64::from(u) - f64::from(u).floor();
        (frac * ((1_u64 << 25) as f64)).floor() as u32
    };
    let folded_of = |u25: u32| -> u32 {
        let q = u25 >> 23;
        let t23 = u25 & 0x7f_ffff;
        if (q & 1) != 0 { t23 ^ 0x7f_ffff } else { t23 }
    };
    let find_preimage = |t23: u32| -> Option<f32> {
        // First search quadrant 0 (u in [0, 0.25)): monotone in x, covers 100% of t23 < 5,340,353 and ~78.5% above.
        let u0 = (f64::from(t23) + 0.5) / ((1_u64 << 25) as f64);
        let base0 = ((u0 / inv_tau_f64) as f32).to_bits();
        let mut lo_u = 0_u32;
        let mut hi_u = u32::MAX;
        for delta in -2_i32..=2_i32 {
            let Some(bits) = base0.checked_add_signed(delta) else {
                continue;
            };
            let xc = f32::from_bits(bits);
            let u25 = u25_of(xc);
            if (u25 >> 23) == 0 && (u25 & 0x7f_ffff) == t23 {
                return Some(xc);
            }
            if u25 < t23 {
                lo_u = lo_u.max(u25);
            } else {
                hi_u = hi_u.min(u25);
            }
        }
        // Monotonicity proof: consecutive f32 values strictly bracket t23 in quadrant 0.
        assert!(
            lo_u < t23 && hi_u > t23,
            "Q0 search failed to bracket t23={t23}: lo={lo_u} hi={hi_u}"
        );
        // Above x = 1.0 (t23 >= 5,340,353), quadrant 1 (folded = t23_q1 ^ 0x7fffff) hits additional odd folded phases.
        let t23_q1 = t23 ^ 0x7f_ffff;
        let u1 = (f64::from((1_u32 << 23) + t23_q1) + 0.5) / ((1_u64 << 25) as f64);
        let base1 = ((u1 / inv_tau_f64) as f32).to_bits();
        for delta in -2_i32..=2_i32 {
            let Some(bits) = base1.checked_add_signed(delta) else {
                continue;
            };
            let xc = f32::from_bits(bits);
            let u25 = u25_of(xc);
            if (u25 >> 23) == 1 && folded_of(u25) == t23 {
                return Some(xc);
            }
        }
        None
    };

    let mut total_tested = 0_u64;
    let mut total_unreachable = 0_u64;
    let mut total_exact_bits = 0_u64;
    let mut total_exact_abs = 0_u64;
    let mut max_ulp = 0_u32;
    let mut first_mismatches = Vec::new();
    const CHUNK: u32 = 1 << 20;
    for chunk_idx in 0..8_u32 {
        let base = chunk_idx * CHUNK;
        let mut xs = Vec::with_capacity(CHUNK as usize);
        let mut phases = Vec::with_capacity(CHUNK as usize);
        for offset in 0..CHUNK {
            let t23 = base + offset;
            if let Some(x) = find_preimage(t23) {
                let got_folded = folded_of(u25_of(x));
                assert_eq!(got_folded, t23, "preimage x={x:e} missed phase {t23}");
                xs.push(x);
                phases.push(t23);
            } else {
                total_unreachable += 1;
            }
        }
        let ys = gpu_sin_batch(&xs);
        for ((&t23, &x), &gpu) in phases.iter().zip(&xs).zip(&ys) {
            let pred = mufu_sin_rtx4090(x);
            total_tested += 1;
            if pred.to_bits() == gpu.to_bits() {
                total_exact_bits += 1;
                total_exact_abs += 1;
            } else {
                let ulp = pred.to_bits().abs_diff(gpu.to_bits());
                max_ulp = max_ulp.max(ulp);
                if pred == gpu {
                    total_exact_abs += 1;
                }
                if first_mismatches.len() < 12 {
                    first_mismatches.push((t23, x, pred, gpu, ulp));
                }
            }
        }
    }
    assert_eq!(
        total_unreachable, 0,
        "every phase in 0..2^23 is reachable in f32 (ulp(x)*inv_tau <= 0.6366*2^-25 on [0, pi/2])"
    );
    assert_eq!(
        total_tested,
        1_u64 << 23,
        "must test all 8,388,608 distinct phases in 0..2^23"
    );
    println!(
        "ALL REACHABLE PHASES IN 0..2^23: bit-exact={total_exact_bits}/{total_tested} ({:.6}%), val-exact={total_exact_abs}/{total_tested}, f32-unreachable={total_unreachable}, max_ulp={max_ulp}",
        (total_exact_bits as f64) * 100.0 / (total_tested as f64)
    );
    for (t23, x, pred, gpu, ulp) in &first_mismatches {
        println!(
            "  phase mismatch t23={t23} (seg={}, dx={}): x={x:.9e} pred={pred:.9e} ({:08x}) gpu={gpu:.9e} ({:08x}) ulp={ulp}",
            t23 >> 17,
            t23 & 0x1_ffff,
            pred.to_bits(),
            gpu.to_bits()
        );
    }
    assert_eq!(
        total_exact_bits, total_tested,
        "portable mufu_sin_rtx4090 must match RTX 4090 bit-for-bit across all reachable phases in 0..2^23"
    );

    // 2. Test all 4 quadrants (262,144 pts across [-2pi, 2pi]) + 65,536 large SPEC arguments up to S=2^24!
    let mut xs_all = Vec::with_capacity(262_144 + 65_536 + 200);
    for i in 0..262_144_u32 {
        let angle = -std::f64::consts::TAU + (i as f64) * (2.0 * std::f64::consts::TAU / 262_144.0);
        xs_all.push(angle as f32);
    }
    // Exact quadrant boundaries and tiny values near 0.
    for &special in &[
        0.0_f32,
        -0.0,
        1.0e-30,
        1.0e-12,
        1.0e-8,
        1.0e-7,
        1.0e-6,
        1.0e-5,
        std::f32::consts::FRAC_PI_2,
        std::f32::consts::PI,
        3.0 * std::f32::consts::FRAC_PI_2,
        std::f32::consts::TAU,
    ] {
        xs_all.push(special);
        xs_all.push(-special);
    }
    // 65,536 seeds spread from 0 up to 2^24 (covering all magnitudes of theta_0).
    for i in 0..65_536_u32 {
        let s = if i < 10_000 {
            i
        } else {
            (i as u64 * 256) as u32
        };
        let k = i % 3;
        let t0 = fma_cpu_f32(s as f32, 91.3458, (k as f32) * 57.123) + 12.345;
        xs_all.push(t0);
    }
    let ys_all = gpu_sin_batch(&xs_all);
    let mut mm_q = Vec::new();
    let mut exact_all = 0_usize;
    let mut max_ulp_all = 0_u32;
    for (&x, &gpu) in xs_all.iter().zip(&ys_all) {
        let pred = mufu_sin_rtx4090(x);
        if pred.to_bits() == gpu.to_bits() {
            exact_all += 1;
        } else {
            let ulp = pred.to_bits().abs_diff(gpu.to_bits());
            max_ulp_all = max_ulp_all.max(ulp);
            if mm_q.len() < 15 {
                mm_q.push((x, pred, gpu, ulp));
            }
        }
    }
    println!(
        "ALL 4 QUADRANTS + SPECIALS + 65K SEEDS UP TO 2^24: bit-exact={exact_all}/{} ({:.6}%), max_ulp={max_ulp_all}",
        xs_all.len(),
        (exact_all as f64) * 100.0 / (xs_all.len() as f64)
    );
    for (x, pred, gpu, ulp) in &mm_q {
        println!(
            "  ALL mismatch x={x:+.9e} ({:08x}): pred={pred:+.9e} ({:08x}) gpu={gpu:+.9e} ({:08x}) ulp={ulp}",
            x.to_bits(),
            pred.to_bits(),
            gpu.to_bits()
        );
    }
    assert_eq!(
        exact_all,
        xs_all.len(),
        "portable mufu_sin_rtx4090 must match RTX 4090 bit-for-bit across all quadrants and 65k seeds"
    );
}
