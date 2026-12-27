//! Run the [Slang](https://shader-slang.org) shader compiler in-process.
//!
//! Slang is linked statically, so there is nothing to install or ship next to the binary.
//!
//! ```no_run
//! use redslang::{Compiler, Request, Target};
//!
//! let mut compiler = Compiler::new()?;
//! let source = r#"
//!     [shader("fragment")]
//!     float4 main() : SV_Target { return float4(1, 0, 0, 1); }
//! "#;
//! let output = compiler.compile(
//!     &Request::new("red.slang", source)
//!         .target(Target::Wgsl)
//!         .target(Target::Hlsl.with_profile("sm_5_0")),
//! )?;
//! println!("{}", output.get(Target::Wgsl).unwrap().text().unwrap());
//! # Ok::<(), redslang::Error>(())
//! ```

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

#[cfg(feature = "codegen")]
pub mod codegen;
mod compiler;
mod declarations;
mod diagnostics;
pub mod dxc;
mod error;
mod fs;
mod gl;
mod reflection;
mod request;
mod sys;

pub use compiler::{CacheUse, Compiler, Output, TargetOutput, slang_version};
pub use diagnostics::{Diagnostic, Diagnostics, Severity};
pub use error::Error;
pub use reflection::repair_json;
pub use request::{
    DebugInfo, EntryPoint, EntryPointArg, GlslLevel, MatrixLayout, Optimization, Request, Stage,
    Target, TargetSpec, sanitize_identifier,
};
