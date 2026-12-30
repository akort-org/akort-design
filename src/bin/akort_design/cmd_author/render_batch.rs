use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use akort_design::engine::render_pool::{render_workers, run_ordered};
use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::error::{DesignError, DesignResult};

use crate::args::{CliErrorDetail, invalid_param, print_error};

use super::json_out::{RenderBatchJsonOutput, RenderBatchNodeOutput, emit_diagnostics_stderr};
use super::profile::{CliProfiler, print_json_with_profile};
use super::render_watch::write_png_output;

pub(super) struct BatchArgs<'a> {
    pub(super) rel: &'a str,
    pub(super) nodes: &'a [String],
    pub(super) req: &'a RenderRequest,
    pub(super) out_dir: Option<&'a Path>,
    pub(super) direct: bool,
    pub(super) is_fig: bool,
    pub(super) json: bool,
}

/// Renders every node from one loaded source; a node that fails leaves the others alone.
pub(super) fn run_render_batch(
    engine: &DesignEngine,
    profiler: CliProfiler,
    args: &BatchArgs<'_>,
) -> DesignResult<u8> {
    let names = output_names(args.nodes)?;
    let node_ids: Vec<&str> = args.nodes.iter().map(String::as_str).collect();
    let session = engine.open_render_session(args.rel, Some(&node_ids), args.req, args.direct)?;
    if let Some(dir) = args.out_dir {
        fs::create_dir_all(dir)?;
    }
    let results = run_ordered(
        &node_ids,
        render_workers(node_ids.len()),
        |index, node_id| {
            let out_p: Option<PathBuf> = args.out_dir.map(|dir| dir.join(&names[index]));
            let rendered = session.render(Some(node_id))?;
            write_png_output(
                args.rel,
                args.direct || args.is_fig,
                (out_p.as_deref(), args.req.look),
                rendered,
            )
        },
        |_| false,
    );
    let profile = profiler.finish()?;

    let failed = results.iter().filter(|result| result.is_err()).count();
    let mut nodes = Vec::with_capacity(results.len());
    for (node_id, mut result) in node_ids.iter().copied().zip(results) {
        if !args.json {
            report_node(args.rel, node_id, &mut result)?;
        }
        let error = result.as_ref().err().map(CliErrorDetail::new);
        nodes.push(RenderBatchNodeOutput {
            node_id,
            result: result.ok(),
            error,
        });
    }
    let rendered = nodes.len() - failed;
    if args.json {
        print_json_with_profile(
            &RenderBatchJsonOutput {
                file: args.rel,
                format: "png",
                rendered,
                failed,
                nodes: &nodes,
            },
            profile.as_ref(),
        )?;
    } else {
        println!(
            "Rendered {rendered}/{} node(s) (png) of `{}`",
            nodes.len(),
            args.rel
        );
    }
    Ok(u8::from(failed > 0))
}

fn report_node(
    rel: &str,
    node_id: &str,
    result: &mut DesignResult<super::json_out::RenderPngOutput>,
) -> DesignResult<()> {
    match result {
        Ok(png) => {
            png.diagnostics = emit_diagnostics_stderr(&png.diagnostics);
            let summary = serde_json::to_string(png).map_err(|err| {
                DesignError::Internal(format!("failed to serialize render summary: {err}"))
            })?;
            println!("Rendered `{rel}` node `{node_id}` (png): {summary}");
        }
        Err(err) => {
            eprintln!("node `{node_id}` failed:");
            print_error(err, false, false);
        }
    }
    Ok(())
}

/// One file name per node; two nodes that would share a file are an error.
fn output_names(nodes: &[String]) -> DesignResult<Vec<String>> {
    let mut owners = BTreeMap::new();
    let mut names = Vec::with_capacity(nodes.len());
    for node in nodes {
        if node.is_empty() {
            return Err(invalid_param("`--node` must not be empty"));
        }
        let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
        let slug: String = node
            .chars()
            .map(|c| if safe(c) { c } else { '_' })
            .collect();
        let name = format!("{slug}.png");
        if let Some(owner) = owners.insert(name.clone(), node) {
            return Err(invalid_param(format!(
                "`--node {owner}` and `--node {node}` would both write `{name}`"
            )));
        }
        names.push(name);
    }
    Ok(names)
}
