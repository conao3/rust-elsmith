pub mod analysis;
pub mod capabilities;
pub mod catalog;
mod diagnostic_generation;
mod diagnostics;
pub mod document;
pub mod elisp_header;
pub mod intel;
pub mod lifecycle;
pub mod lsp;
pub mod navigation;
#[doc(hidden)]
pub mod oracle;
pub mod position;
pub mod project;
pub mod scope_rule;
pub mod semantic;
pub mod signature;
pub mod syntax;
pub mod trust;
pub mod workspace;

mod framing;
