//! LaTeX support for BiWrite: finding the project's root and engine,
//! compiling with the installed TeX distribution, reading the log,
//! SyncTeX in both directions, paper templates, and the Chinese mirror as
//! a compilable document. No Tauri dependency, so all of it is testable
//! with `cargo test`.

mod archive;
pub mod bundle;
pub mod cjk;
pub mod compile;
pub mod locate;
pub mod log;
pub mod mirror;
pub mod packages;
pub mod project;
pub mod synctex;
pub mod templates;
pub mod tidy;
pub mod toolchain;

pub use bundle::{Bundle, bundle, copy_bundle};
pub use compile::{CompileError, Compiled, Job, Outcome, compile};
pub use locate::{find_words, locate};
pub use log::{Issue, Severity};
pub use mirror::{
    CHECK_BASELINE_DIR, CHECK_DIR, CHECK_MIRROR_DIR, EN_MIRROR_DIR, MIRROR_DIR, bibliographies,
    redirect_include, with_chinese, with_chinese_compat, with_compat_preamble,
};
pub use project::{
    Engine, ProjectError, clean, engine_for, find_main, is_main, project_engine, root_for,
    tex_files,
};
pub use synctex::{PdfBox, SourcePoint, SyncError};
pub use templates::{Draft, Manifest, Template, TemplateError};
pub use toolchain::{Toolchain, detect, find_bin};
