pub mod model;
pub mod parse;
pub mod render;
pub mod review_context;
pub mod rules;
pub mod schema;
pub mod store;

use std::path::Path;

pub use review_context::{AdrCache, review_prompt_block};

pub fn has_adr_dir(repo: &str) -> bool {
    store::has_adr_dir(Path::new(repo), None)
}
