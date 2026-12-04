mod ensure;
mod sources;
mod types;

pub use ensure::{ensure_game_files_from_manifest_with_pool, ensure_manifest_delta_with_pool};
pub use sources::{inspect_reuse_installations, read_local_game_files, resolve_file_reuse_roots};
pub use types::{FileEnsureSummary, FileMaterializationConfig};
