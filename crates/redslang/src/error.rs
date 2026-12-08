use std::fmt;

use crate::diagnostics::Diagnostics;

/// What went wrong; [`Error::Compile`] is the shader's fault, the rest are not.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The shader failed to compile; the diagnostics say why.
    Compile {
        /// What Slang said.
        diagnostics: Diagnostics,
        /// As [`Output::declarations`](crate::Output::declarations), when the modules loaded before the
        /// compile failed.
        declarations: Option<String>,
    },
    /// A request cannot be passed to Slang: an interior NUL, an unknown profile, no targets.
    InvalidInput(String),
    /// A Slang call failed for a reason unrelated to the shader.
    Slang {
        /// What was being done.
        call: &'static str,
        /// The `SlangResult` or shim status.
        code: i32,
        /// Whatever Slang said about it.
        message: String,
    },
}

impl Error {
    /// True for [`Error::Compile`], an error in the shader rather than in the tooling.
    pub fn is_compile_error(&self) -> bool {
        matches!(self, Error::Compile { .. })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Compile { diagnostics, .. } if diagnostics.raw.trim().is_empty() => {
                f.write_str("shader compilation failed without diagnostics")
            }
            Error::Compile { diagnostics, .. } => {
                write!(
                    f,
                    "shader compilation failed:\n{}",
                    diagnostics.raw.trim_end()
                )
            }
            Error::InvalidInput(message) => f.write_str(message),
            Error::Slang {
                call,
                code,
                message,
            } => {
                write!(f, "{call} failed ({code:#x})", code = *code as u32)?;
                if !message.trim().is_empty() {
                    write!(f, ": {}", message.trim())?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for Error {}
