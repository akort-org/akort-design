//! Shader modules and render pipelines that compile when a frame first uses them.
//!
//! Compile errors surface at that first use, through the active error scope or `GpuContext::first_uncaptured_error`.

use std::borrow::Cow;
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use super::pack::PosVertex;
use super::pipelines::MSAA_SAMPLES;

/// WGSL source that wgpu parses for the first pipeline compiled from it; clones share the module.
#[derive(Debug, Clone)]
pub(super) struct LazyShader(Arc<ShaderSlot>);

#[derive(Debug)]
struct ShaderSlot {
    device: wgpu::Device,
    label: &'static str,
    source: Cow<'static, str>,
    module: OnceLock<wgpu::ShaderModule>,
}

impl LazyShader {
    pub(super) fn new(
        device: &wgpu::Device,
        label: &'static str,
        source: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self(Arc::new(ShaderSlot {
            device: device.clone(),
            label,
            source: source.into(),
            module: OnceLock::new(),
        }))
    }

    fn module(&self) -> &wgpu::ShaderModule {
        let slot = &*self.0;
        slot.module.get_or_init(|| {
            slot.device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some(slot.label),
                    source: wgpu::ShaderSource::Wgsl(slot.source.clone()),
                })
        })
    }
}

/// A render pipeline that compiles, once, when it is first dereferenced; pass it on as this type to keep it uncompiled.
#[derive(Debug, Clone)]
pub struct LazyPipeline(Arc<PipelineSlot>);

#[derive(Debug)]
struct PipelineSlot {
    label: &'static str,
    program: Program,
    fragment: &'static str,
    target: Target,
    pipeline: OnceLock<wgpu::RenderPipeline>,
}

impl Deref for LazyPipeline {
    type Target = wgpu::RenderPipeline;

    fn deref(&self) -> &wgpu::RenderPipeline {
        self.0.pipeline.get_or_init(|| self.0.compile())
    }
}

impl LazyPipeline {
    /// Whether both are the same pipeline; compiles neither.
    pub(super) fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    #[cfg(test)]
    pub(super) fn label(&self) -> &'static str {
        self.0.label
    }

    #[cfg(test)]
    pub(super) fn is_compiled(&self) -> bool {
        self.0.pipeline.get().is_some()
    }
}

impl PipelineSlot {
    fn compile(&self) -> wgpu::RenderPipeline {
        let _span = crate::perf::span(crate::perf::Stage::GpuPipelineCompile);
        crate::perf::count(crate::perf::Counter::PipelinesCompiled, 1);
        let (program, target) = (&self.program, &self.target);
        let module = program.shader.module();
        let device = &program.shader.0.device;
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(self.label),
            layout: Some(&program.layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some(program.vertex),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: program.buffers,
            },
            // Never culled: the stencil and high-winding fans need both orientations.
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: target.depth_stencil.clone(),
            multisample: wgpu::MultisampleState {
                count: target.samples,
                ..Default::default()
            },
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some(self.fragment),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(target.color.clone())],
            }),
            multiview_mask: None,
            cache: None,
        })
    }
}

/// One shader, layout and vertex entry point shared by a family of pipelines.
#[derive(Debug, Clone)]
pub(super) struct Program {
    pub(super) shader: LazyShader,
    pub(super) layout: wgpu::PipelineLayout,
    pub(super) vertex: &'static str,
    pub(super) buffers: &'static [Option<wgpu::VertexBufferLayout<'static>>],
}

const POSITIONS: &[Option<wgpu::VertexBufferLayout<'static>>] = &[Some(wgpu::VertexBufferLayout {
    array_stride: PosVertex::SIZE as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &[wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x2,
        offset: 0,
        shader_location: 0,
    }],
})];

impl Program {
    pub(super) fn vertices(
        shader: &LazyShader,
        layout: &wgpu::PipelineLayout,
        vertex: &'static str,
    ) -> Self {
        Self {
            shader: shader.clone(),
            layout: layout.clone(),
            vertex,
            buffers: POSITIONS,
        }
    }

    pub(super) fn fullscreen(
        shader: &LazyShader,
        layout: &wgpu::PipelineLayout,
        vertex: &'static str,
    ) -> Self {
        Self {
            buffers: &[],
            ..Self::vertices(shader, layout, vertex)
        }
    }

    pub(super) fn pipeline(
        &self,
        label: &'static str,
        fragment: &'static str,
        target: Target,
    ) -> LazyPipeline {
        let pipeline = LazyPipeline(Arc::new(PipelineSlot {
            label,
            program: self.clone(),
            fragment,
            target,
            pipeline: OnceLock::new(),
        }));
        #[cfg(test)]
        recording::note(&pipeline);
        pipeline
    }
}

/// Attachment state of one pipeline; the default is an unblended full write.
#[derive(Debug)]
pub(super) struct Target {
    color: wgpu::ColorTargetState,
    samples: u32,
    depth_stencil: Option<wgpu::DepthStencilState>,
}

impl Target {
    pub(super) fn single(format: wgpu::TextureFormat) -> Self {
        Self {
            color: format.into(),
            samples: 1,
            depth_stencil: None,
        }
    }

    pub(super) fn msaa(format: wgpu::TextureFormat) -> Self {
        Self {
            samples: MSAA_SAMPLES,
            ..Self::single(format)
        }
    }

    pub(super) fn blend(mut self, blend: Option<wgpu::BlendState>) -> Self {
        self.color.blend = blend;
        self
    }

    pub(super) fn write_mask(mut self, write_mask: wgpu::ColorWrites) -> Self {
        self.color.write_mask = write_mask;
        self
    }

    pub(super) fn depth_stencil(mut self, state: wgpu::DepthStencilState) -> Self {
        self.depth_stencil = Some(state);
        self
    }
}

/// Lists every pipeline that a constructor declares, so that no test needs a list of its own.
#[cfg(test)]
pub(super) mod recording {
    use std::cell::RefCell;

    use super::LazyPipeline;

    thread_local! {
        static DECLARED: RefCell<Option<Vec<LazyPipeline>>> = const { RefCell::new(None) };
    }

    pub(super) fn note(pipeline: &LazyPipeline) {
        DECLARED.with_borrow_mut(|declared| {
            if let Some(declared) = declared {
                declared.push(pipeline.clone());
            }
        });
    }

    pub(in crate::raster::gpu) fn declared_by<T>(
        build: impl FnOnce() -> T,
    ) -> (T, Vec<LazyPipeline>) {
        DECLARED.set(Some(Vec::new()));
        let built = build();
        (built, DECLARED.take().unwrap_or_default())
    }
}
