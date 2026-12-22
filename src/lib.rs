#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_types,
        clippy::disallowed_methods,
        clippy::disallowed_macros,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::dbg_macro,
        clippy::exit,
        clippy::mem_forget,
        clippy::print_stdout,
        clippy::print_stderr,
    )
)]

pub mod error;
pub mod fixtures;
pub mod fs;
pub(crate) mod fs_section;
pub mod ir;
pub mod limits;
pub mod traits;

pub mod assets;
pub mod codegen;
pub mod engine;
pub mod inspector_bridge;
pub mod kiwi;
pub mod lang;
pub mod layout;
pub mod linker;
pub mod lint;
pub mod mcp;
pub mod parity;
pub mod raster;
pub mod scene;
pub mod split_io;
pub mod text_icons;
pub mod variables;
pub mod vcs;
