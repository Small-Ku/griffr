use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use compio::fs::File;

use super::{bad, Decoder};

/// A checkpoint generation can be consumed once. Cloning a task does not
/// allow it to resume the same generation or take a later generation's state.
#[doc(hidden)]
#[derive(Clone)]
pub struct HdiffCheckpoint {
    state: Arc<Mutex<Option<Cursor>>>,
    initial: bool,
    #[cfg(test)]
    panic_after_take: bool,
    #[cfg(test)]
    storage_full_on_allocate: bool,
}

struct Cursor {
    resume: Option<Resume>,
}

struct Resume {
    decoder: Decoder,
    base: FileStamp,
    patch: FileStamp,
    output_id: (u64, u128),
    allocation: std::fs::File,
    allocation_confirmed: bool,
}

impl Default for HdiffCheckpoint {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(Some(Cursor { resume: None }))),
            initial: true,
            #[cfg(test)]
            panic_after_take: false,
            #[cfg(test)]
            storage_full_on_allocate: false,
        }
    }
}

impl std::fmt::Debug for HdiffCheckpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HdiffCheckpoint")
            .field("initial", &self.initial)
            .finish_non_exhaustive()
    }
}

impl HdiffCheckpoint {
    pub(crate) fn is_initial(&self) -> bool {
        self.initial
    }

    pub(crate) fn written(&self) -> u64 {
        self.state
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|cursor| cursor.resume.as_ref())
            .map_or(0, |resume| resume.decoder.written)
    }

    pub(crate) fn has_preallocated_output(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|cursor| cursor.resume.as_ref())
            .is_some_and(|resume| resume.allocation_confirmed)
    }

    #[cfg(test)]
    pub(crate) fn inject_panic_after_take(&mut self) {
        self.panic_after_take = true;
    }

    #[cfg(test)]
    pub(crate) fn inject_storage_full_on_allocate(&mut self) {
        self.storage_full_on_allocate = true;
    }

    /// Take exclusive ownership before any I/O. Error or cancellation consumes
    /// the checkpoint. Recovery rebuilds the unpublished output from the plan.
    pub(crate) async fn advance(
        self,
        base_path: &Path,
        patch_path: &Path,
        output_path: &Path,
        expected_size: u64,
        budget: usize,
    ) -> io::Result<Option<Self>> {
        let cursor = self
            .state
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| bad("HDiff checkpoint was already consumed"))?;
        #[cfg(test)]
        assert!(
            !self.panic_after_take,
            "injected panic after taking HDiff cursor"
        );

        // File handles are reopened on each dispatcher runtime so no driver
        // registration crosses a WorkUnit boundary.
        let base = File::open(base_path).await?;
        let patch = File::open(patch_path).await?;
        let original_base = FileStamp::read(&base).await?;
        let original_patch = FileStamp::read(&patch).await?;
        let (mut decoder, expected_output_id, allocation, allocation_confirmed) =
            match cursor.resume {
                Some(resume) => {
                    if resume.decoder.header.new_size != expected_size {
                        return Err(bad("HDiff output size differs from planned size"));
                    }
                    if resume.base != original_base || resume.patch != original_patch {
                        return Err(bad("HDiff base or patch changed between WorkUnits"));
                    }
                    (
                        resume.decoder,
                        Some(resume.output_id),
                        resume.allocation,
                        resume.allocation_confirmed,
                    )
                }
                None => {
                    let decoder = Decoder::start(&base, &patch).await?;
                    if decoder.header.new_size != expected_size {
                        return Err(bad("HDiff output size differs from planned size"));
                    }
                    let (allocation, confirmed) = allocate_output(
                        output_path,
                        expected_size,
                        #[cfg(test)]
                        self.storage_full_on_allocate,
                    )
                    .await?;
                    (decoder, None, allocation, confirmed)
                }
            };
        let mut output = compio::fs::OpenOptions::new()
            .write(true)
            .open(output_path)
            .await?;
        let stamp = FileStamp::read(&output).await?;
        if expected_output_id.is_some_and(|id| id != stamp.id) || stamp.len != decoder.written {
            return Err(bad("HDiff temporary output changed between WorkUnits"));
        }

        let result = match decoder.advance(&base, &patch, &mut output, budget).await {
            Ok(true) => output.sync_all().await.map(|()| true),
            result => result,
        };
        let closed = output.close().await;
        let completed = result?;
        closed?;
        if completed {
            return Ok(None);
        }

        Ok(Some(Self {
            state: Arc::new(Mutex::new(Some(Cursor {
                resume: Some(Resume {
                    decoder,
                    base: original_base,
                    patch: original_patch,
                    output_id: stamp.id,
                    allocation,
                    allocation_confirmed,
                }),
            }))),
            initial: false,
            #[cfg(test)]
            panic_after_take: false,
            #[cfg(test)]
            storage_full_on_allocate: false,
        }))
    }
}

/// Keep an unregistered handle so the Windows allocation survives closing
/// the compio execution handles. It is owned by the decoder until the last
/// byte is written (or until an error/cancellation discards the candidate).
async fn allocate_output(
    path: &Path,
    bytes: u64,
    #[cfg(test)] storage_full_on_allocate: bool,
) -> io::Result<(std::fs::File, bool)> {
    let path = path.to_path_buf();
    use crate::error::Error;

    // The decode WorkUnit owns a CPU slot. The shared blocking pool is
    // sized for CPU + non-CPU blocking work plus compio fallback headroom.
    crate::compat_fs::run_blocking("HDiff output allocation", move || {
        let file = create_allocated_output(
            &path,
            bytes,
            #[cfg(test)]
            storage_full_on_allocate,
        )?;
        Ok(file)
    })
    .await
    .map_err(|error| match error {
        Error::IoAt { source, .. } | Error::Io(source) => source,
        other => io::Error::other(other),
    })
}

fn create_allocated_output(
    path: &Path,
    bytes: u64,
    #[cfg(test)] storage_full_on_allocate: bool,
) -> crate::error::Result<(std::fs::File, bool)> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    #[cfg(test)]
    if storage_full_on_allocate {
        // Exercise the error boundary after creating the unpublished file,
        // without filling a shared physical volume or requiring a mount.
        return Err(crate::error::Error::IoAt {
            action: "write to file",
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::StorageFull,
                "injected allocation storage full",
            ),
        });
    }
    let confirmed = crate::preallocate_file(&file, path, bytes)?;
    Ok((file, confirmed))
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    id: (u64, u128),
    len: u64,
    #[cfg(windows)]
    modified: u64,
    #[cfg(unix)]
    modified: std::time::SystemTime,
}

impl FileStamp {
    #[cfg(windows)]
    async fn read(file: &File) -> io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED};
        use windows_sys::Win32::Storage::FileSystem::{
            FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
            BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO,
        };

        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // The open compio file owns the borrowed handle throughout this call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
        let combine = |hi, lo| (u64::from(hi) << 32) | u64::from(lo);
        // ReFS needs the full 128-bit ID. Older file systems can return
        // only the legacy 64-bit ID from BY_HANDLE_FILE_INFORMATION.
        let mut file_id = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
        let id = if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                file_id.as_mut_ptr().cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        } != 0
        {
            let file_id = unsafe { file_id.assume_init() };
            (
                file_id.VolumeSerialNumber,
                u128::from_le_bytes(file_id.FileId.Identifier),
            )
        } else {
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED) => (
                    u64::from(info.dwVolumeSerialNumber),
                    u128::from(combine(info.nFileIndexHigh, info.nFileIndexLow)),
                ),
                _ => return Err(error),
            }
        };
        Ok(Self {
            id,
            len: combine(info.nFileSizeHigh, info.nFileSizeLow),
            modified: combine(
                info.ftLastWriteTime.dwHighDateTime,
                info.ftLastWriteTime.dwLowDateTime,
            ),
        })
    }

    #[cfg(unix)]
    async fn read(file: &File) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata().await?;
        Ok(Self {
            id: (metadata.dev(), u128::from(metadata.ino())),
            len: metadata.len(),
            modified: metadata.modified()?,
        })
    }
}
