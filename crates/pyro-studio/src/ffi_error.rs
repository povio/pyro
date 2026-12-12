//! The error of the structure FFI (kept apart from `ffi.rs`).

#[derive(Debug, uniffi::Error)]
pub enum StructureError {
    Failed(String),
}

impl std::fmt::Display for StructureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StructureError::Failed(s) => write!(f, "{s}"),
        }
    }
}
