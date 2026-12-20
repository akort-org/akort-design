pub mod code_connect;
pub mod emitters;

pub use code_connect::{
    collect_subtree_code_connect, get_code_connect_map, get_code_connect_map_mcp,
    validate_code_connect_entry, validate_code_connect_source,
};
pub use emitters::{
    DesignContextOutput, TargetFramework, get_design_context, get_design_context_mcp,
    select_framework,
};
