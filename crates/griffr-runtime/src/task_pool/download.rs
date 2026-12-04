use std::io::{self, ErrorKind, Read};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::{ArtifactDigest, ArtifactExpectation, ArtifactProof, ArtifactSource, ContentHash};
use griffr_hypergryph_api::protocol::{byte_range_from, RANGE_HEADER, USER_AGENT_HEADER};
use tracing::debug;

use super::types::DownloadResumeState;

const DEFAULT_DOWNLOAD_SEND_TIMEOUT_SECS: u64 = 60;
const DEFAULT_DOWNLOAD_BODY_TIMEOUT_SECS: u64 = 15 * 60;
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(100);

fn duration_from_env_secs(var: &str, default_secs: u64) -> Duration {
    let secs = std::env::var(var)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(default_secs);
    Duration::from_secs(secs)
}

pub(crate) fn download_timeouts() -> (Duration, Duration) {
    static TIMEOUTS: OnceLock<(Duration, Duration)> = OnceLock::new();
    *TIMEOUTS.get_or_init(|| {
        (
            duration_from_env_secs(
                "GRIFFR_DOWNLOAD_SEND_TIMEOUT_SECS",
                DEFAULT_DOWNLOAD_SEND_TIMEOUT_SECS,
            ),
            duration_from_env_secs(
                "GRIFFR_DOWNLOAD_BODY_TIMEOUT_SECS",
                DEFAULT_DOWNLOAD_BODY_TIMEOUT_SECS,
            ),
        )
    })
}

pub(crate) enum DownloadPreparation {
    Done(ArtifactProof),
    Resume(DownloadResumeState),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DownloadProgress {
    Advanced(u64),
    Reset(u64),
}

/// Result of one bounded streaming download that was verified and discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamingDownloadReport {
    /// Number of bytes verified before the temporary destination was removed.
    pub bytes: u64,
    /// Wall-clock duration of the download and verification.
    pub elapsed: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PrefixStamp {
    id: (u64, u128),
    pub(crate) len: u64,
    modified: u128,
    links: u64,
    regular: bool,
}

#[cfg(windows)]
impl PrefixStamp {
    fn read(file: &impl std::os::windows::io::AsRawHandle) -> io::Result<Self> {
        use windows_sys::Win32::Storage::FileSystem::{
            FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
            BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO,
        };
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        let mut id = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
        // Both queries borrow the same live handle; successful calls initialize the output.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
        let combine = |high, low| (u64::from(high) << 32) | u64::from(low);
        let id = if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                id.as_mut_ptr().cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        } != 0
        {
            let id = unsafe { id.assume_init() };
            (
                id.VolumeSerialNumber,
                u128::from_le_bytes(id.FileId.Identifier),
            )
        } else {
            return Err(io::Error::last_os_error());
        };
        Ok(Self {
            id,
            len: combine(info.nFileSizeHigh, info.nFileSizeLow),
            modified: u128::from(combine(
                info.ftLastWriteTime.dwHighDateTime,
                info.ftLastWriteTime.dwLowDateTime,
            )),
            links: u64::from(info.nNumberOfLinks),
            regular: info.dwFileAttributes & (0x10 | 0x400) == 0,
        })
    }
}

#[cfg(unix)]
impl PrefixStamp {
    fn read(file: &impl std::os::fd::AsRawFd) -> io::Result<Self> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // The caller owns the borrowed descriptor.
        if unsafe { libc::fstat(file.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let stat = unsafe { stat.assume_init() };
        Ok(Self {
            id: (stat.st_dev as u64, stat.st_ino as u128),
            len: stat.st_size as u64,
            modified: stat.st_mtime as u128 * 1_000_000_000 + stat.st_mtime_nsec as u128,
            links: stat.st_nlink as u64,
            regular: stat.st_mode & libc::S_IFMT == libc::S_IFREG,
        })
    }
}

fn reject_link(path: &Path) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let linked = metadata.file_type().is_symlink();
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        linked || metadata.file_attributes() & 0x400 != 0
    };
    if linked {
        return Err(Error::Message {
            context: "Download error: ",
            detail: format!("Refusing direct write through link {}", path.display()),
        });
    }
    Ok(())
}

pub(super) fn check_direct_path(root: &Path, dest: &Path) -> Result<()> {
    let relative = dest.strip_prefix(root).map_err(|_| Error::Message {
        context: "Download error: ",
        detail: format!("Destination outside install root: {}", dest.display()),
    })?;
    let mut path = root.to_path_buf();
    for component in relative.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(Error::Message {
                context: "Download error: ",
                detail: format!("Invalid direct write path {}", dest.display()),
            });
        }
        path.push(component);
        reject_link(&path)?;
    }
    Ok(())
}

fn prepare_direct_download(
    dest: &Path,
    root: &Path,
    logical_path: &str,
    expected_hash: &ContentHash,
    expected_size: Option<u64>,
) -> Result<DownloadPreparation> {
    check_direct_path(root, dest)?;
    // The destination is the only resumable payload in this batch.
    super::fs_ops::retire_download_partial(dest);
    let fresh = || DownloadPreparation::Resume(DownloadResumeState::new(0, expected_hash.hasher()));
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0).custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = match options.open(dest) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(fresh()),
        Err(e) => return Err(e.into()),
    };
    let stamp = PrefixStamp::read(&file)?;
    if !stamp.regular {
        return Err(Error::Message {
            context: "Download error: ",
            detail: format!("Destination is not a regular file: {}", dest.display()),
        });
    }
    if stamp.links != 1 || stamp.len == 0 || expected_size.is_none_or(|size| stamp.len > size) {
        drop(file);
        std::fs::remove_file(dest)?;
        return Ok(fresh());
    }
    let mut hasher = expected_hash.hasher();
    let mut remaining = stamp.len;
    super::blocking_buffer::with_blocking_io_buffer(|buf| -> Result<()> {
        while remaining != 0 {
            let count = remaining.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..count])?;
            hasher.update(&buf[..count]);
            remaining -= count as u64;
        }
        Ok(())
    })?;
    if PrefixStamp::read(&file)? != stamp {
        return Err(Error::Message {
            context: "Download error: ",
            detail: format!(
                "Destination changed during prefix verification: {}",
                dest.display()
            ),
        });
    }
    drop(file);
    if expected_size == Some(stamp.len) {
        let actual = hasher.finalize();
        if actual == *expected_hash {
            let expectation =
                ArtifactExpectation::new(logical_path, expected_hash.clone(), expected_size);
            let proof = super::fs_ops::commit_observed_artifact(
                dest,
                dest,
                &expectation,
                ArtifactSource::Download,
                &ArtifactDigest::new(stamp.len, actual),
            )?;
            return Ok(DownloadPreparation::Done(proof));
        }
        std::fs::remove_file(dest)?;
        return Ok(fresh());
    }
    Ok(DownloadPreparation::Resume(
        DownloadResumeState::with_prefix(stamp, hasher),
    ))
}

/// Inspects a partial download and computes the incremental content-hash prefix in a
/// CPU admission before the async transfer task is submitted to Dispatcher.
pub(crate) fn prepare_download(
    dest: &Path,
    logical_path: &str,
    expected_hash: &ContentHash,
    expected_size: Option<u64>,
    direct_write_root: Option<&Path>,
) -> Result<DownloadPreparation> {
    if let Some(root) = direct_write_root {
        return prepare_direct_download(dest, root, logical_path, expected_hash, expected_size);
    }
    let part_path = super::fs_ops::make_partial_download_path(dest)?;
    let metadata = match std::fs::metadata(&part_path) {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == ErrorKind::NotFound => {
            return Ok(DownloadPreparation::Resume(DownloadResumeState::new(
                0,
                expected_hash.hasher(),
            )));
        }
        Err(source) => {
            return Err(Error::IoAt {
                action: "query file metadata/stat for",
                path: part_path,
                source,
            });
        }
    };
    if !metadata.is_file() {
        return Err(Error::Message {
            context: "Download error: ",
            detail: format!(
                "Partial download path is not a file: {}",
                part_path.display()
            ),
        });
    }

    let partial_len = metadata.len();
    if let Some(expected_size) = expected_size {
        if partial_len > expected_size {
            std::fs::remove_file(&part_path).map_err(|source| Error::IoAt {
                action: "remove file or directory",
                path: part_path.clone(),
                source,
            })?;
            return Ok(DownloadPreparation::Resume(DownloadResumeState::new(
                0,
                expected_hash.hasher(),
            )));
        }
        if partial_len == expected_size {
            let actual_hash = super::verify::file_hash(&part_path, expected_hash)?;
            if actual_hash == *expected_hash {
                let expectation = ArtifactExpectation::new(
                    logical_path,
                    expected_hash.clone(),
                    Some(expected_size),
                );
                let digest = ArtifactDigest::new(partial_len, actual_hash);
                let proof = super::fs_ops::commit_observed_artifact(
                    &part_path,
                    dest,
                    &expectation,
                    ArtifactSource::Download,
                    &digest,
                )?;
                return Ok(DownloadPreparation::Done(proof));
            }
            std::fs::remove_file(&part_path).map_err(|source| Error::IoAt {
                action: "remove file or directory",
                path: part_path.clone(),
                source,
            })?;
            return Ok(DownloadPreparation::Resume(DownloadResumeState::new(
                0,
                expected_hash.hasher(),
            )));
        }
    }

    let mut hasher = expected_hash.hasher();
    super::fs_ops::hash_file_prefix_into_hasher(&part_path, partial_len, &mut hasher)?;
    Ok(DownloadPreparation::Resume(DownloadResumeState::new(
        partial_len,
        hasher,
    )))
}

pub(crate) async fn do_prepared_download(
    user_agent: &str,
    url: &str,
    dest: &Path,
    write_path: &Path,
    logical_path: &str,
    expected_hash: &ContentHash,
    expected_size: Option<u64>,
    resume: DownloadResumeState,
    progress_buffer_bytes: usize,
    on_progress: Option<impl Fn(DownloadProgress) + Send + 'static>,
) -> Result<ArtifactProof> {
    let (send_timeout, body_timeout) = download_timeouts();
    let part_path = write_path.to_path_buf();
    let direct = write_path == dest;
    let resume_offset = resume.offset;
    let prefix = resume.prefix.clone();
    if direct && resume_offset != 0 && prefix.is_none() {
        return Err(Error::Message {
            context: "Download error: ",
            detail: "Direct resume requires a verified single-link prefix".into(),
        });
    }
    let prepared_hasher = resume.take_hasher();
    let url_owned = url.to_string();
    let user_agent_owned = user_agent.to_string();
    let part_path_for_write = part_path.clone();
    let (written, actual_hash) = {
        thread_local! {
            static CLIENT: cyper::Client = cyper::Client::new().expect("Failed to create thread-local HTTP client");
        }
        let client = CLIENT.with(|c| c.clone());
        let mut request = client.get(&url_owned)?;
        request = request
            .header(USER_AGENT_HEADER, user_agent_owned.clone())
            .map_err(|e| Error::Message {
                context: "Download error: ",
                detail: format!("Failed to attach User-Agent header: {e}"),
            })?;
        if resume_offset > 0 {
            request = request
                .header(RANGE_HEADER, byte_range_from(resume_offset))
                .map_err(|e| Error::Message {
                    context: "Download error: ",
                    detail: format!("Failed to set Range header for resume: {e}"),
                })?;
            debug!(
                "resuming download from byte {} for {}",
                resume_offset, url_owned
            );
        }
        let mut response = compio::time::timeout(send_timeout, request.send())
            .await?
            .map_err(|e| Error::Message {
                context: "Download error: ",
                detail: format!("Failed to download {}: {e}", url_owned),
            })?;
        // A rejected range must return through admission to reserve the full
        // replacement rather than writing more than the remaining-byte lease.
        let invalid_range = direct
            && resume_offset > 0
            && response.status().as_u16() == 206
            && expected_size.is_some_and(|size| {
                let expected = format!("bytes {resume_offset}-{}/{size}", size - 1);
                response
                    .headers()
                    .get("content-range")
                    .and_then(|value| value.to_str().ok())
                    != Some(expected.as_str())
            });
        if direct
            && resume_offset > 0
            && (matches!(response.status().as_u16(), 200 | 416) || invalid_range)
        {
            let path = part_path_for_write.clone();
            let stamp = prefix.clone();
            crate::compat_fs::run_blocking("discard rejected direct prefix", move || {
                let file = std::fs::File::open(&path)?;
                if Some(PrefixStamp::read(&file)?) != stamp {
                    return Err(Error::Message {
                        context: "Download error: ",
                        detail: "Destination changed before restarting download".into(),
                    });
                }
                drop(file);
                std::fs::remove_file(&path)?;
                Ok(())
            })
            .await?;
            if let Some(ref callback) = on_progress {
                callback(DownloadProgress::Reset(0));
            }
            return Err(Error::Message {
                context: "Download error: ",
                detail: "Range rejected; restart through download admission".into(),
            });
        }
        let mut progress_reset = false;
        if resume_offset > 0 && response.status().as_u16() == 416 {
            match compio::fs::remove_file(&part_path_for_write).await {
                Ok(()) => {}
                Err(source) if source.kind() == ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(Error::IoAt {
                        action: "remove file or directory",
                        path: part_path_for_write.clone(),
                        source,
                    })
                }
            }
            if let Some(ref callback) = on_progress {
                callback(DownloadProgress::Reset(0));
            }
            progress_reset = true;
            debug!(
                "server rejected resume offset {}; restarting {} from byte zero",
                resume_offset, url_owned
            );

            let retry_request = client
                .get(&url_owned)?
                .header(USER_AGENT_HEADER, user_agent_owned.clone())
                .map_err(|e| Error::Message {
                    context: "Download error: ",
                    detail: format!("Failed to attach User-Agent header: {e}"),
                })?;
            response = compio::time::timeout(send_timeout, retry_request.send())
                .await?
                .map_err(|e| Error::Message {
                    context: "Download error: ",
                    detail: format!(
                        "Failed to restart download {} after HTTP 416: {e}",
                        url_owned
                    ),
                })?;
        }

        let status = response.status();
        if !status.is_success() {
            return Err(Error::Message {
                context: "Download error: ",
                detail: format!("HTTP error {}", status),
            });
        }

        if let Some(parent) = part_path_for_write.parent() {
            compio::fs::create_dir_all(parent)
                .await
                .map_err(|e| Error::IoAt {
                    action: "create directory",
                    path: parent.to_path_buf(),
                    source: e,
                })?;
        }

        let resume_effective = resume_offset > 0 && status.as_u16() == 206;
        if resume_offset > 0 && !resume_effective && !progress_reset {
            if let Some(ref callback) = on_progress {
                callback(DownloadProgress::Reset(0));
            }
            debug!(
                "server ignored resume range at byte {}; restarting {} from byte zero",
                resume_offset, url_owned
            );
        }
        let mut open_options = compio::fs::OpenOptions::new();
        open_options.write(true);
        if direct {
            #[cfg(windows)]
            {
                open_options.share_mode(0);
                open_options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
            }
            #[cfg(unix)]
            open_options.custom_flags(libc::O_NOFOLLOW);
        }
        if direct && resume_effective {
            // Open existing without truncation; verify its handle below.
        } else if direct {
            // This caller owns the destination. Unlink, never truncate a
            // possibly shared old inode; create_new rejects a competing path.
            match compio::fs::remove_file(&part_path_for_write).await {
                Ok(()) => {}
                Err(source) if source.kind() == ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(Error::IoAt {
                        action: "remove file",
                        path: part_path_for_write.clone(),
                        source,
                    })
                }
            }
            open_options.create_new(true);
        } else {
            open_options.create(true).truncate(!resume_effective);
        }
        let out = open_options
            .open(&part_path_for_write)
            .await
            .map_err(|e| Error::IoAt {
                action: "open file",
                path: part_path_for_write.clone(),
                source: e,
            })?;

        if direct && resume_effective {
            let validation = PrefixStamp::read(&out)
                .map_err(Error::from)
                .and_then(|actual| {
                    if Some(actual) == prefix {
                        Ok(())
                    } else {
                        Err(Error::Message {
                            context: "Download error: ",
                            detail: "Destination changed after prefix verification".into(),
                        })
                    }
                });
            if let Err(error) = validation {
                return super::download_write::close_http_output(
                    out,
                    &part_path_for_write,
                    Err(error),
                )
                .await;
            }
        }

        // Windows releases unused allocation on handle close. Linux KEEP_SIZE
        // survives close, so resumable files grow as written on that platform.
        #[cfg(windows)]
        if let Some(expected_size) = expected_size {
            if let Err(error) = crate::preallocate_file(&out, &part_path_for_write, expected_size) {
                return super::download_write::close_http_output(
                    out,
                    &part_path_for_write,
                    Err(error),
                )
                .await;
            }
        }

        let mut hasher = if resume_effective {
            prepared_hasher
        } else {
            expected_hash.hasher()
        };
        let start_offset = if resume_effective { resume_offset } else { 0 };
        let mut last_reported_bytes = start_offset;
        let mut last_reported_at = Instant::now();
        let progress_threshold = (progress_buffer_bytes as u64).max(1);
        let progress = &on_progress;
        let (out, total_written) = super::download_write::write_http_body(
            response.bytes_stream(),
            out,
            &part_path_for_write,
            &url_owned,
            start_offset,
            body_timeout,
            |chunk| hasher.update(chunk),
            |written| {
                if let Some(callback) = progress.as_ref() {
                    let byte_threshold_reached =
                        written.saturating_sub(last_reported_bytes) >= progress_threshold;
                    if byte_threshold_reached
                        || last_reported_at.elapsed() >= PROGRESS_EMIT_INTERVAL
                    {
                        callback(DownloadProgress::Advanced(written));
                        last_reported_bytes = written;
                        last_reported_at = Instant::now();
                    }
                }
            },
        )
        .await?;
        if let Some(callback) = on_progress.as_ref() {
            if total_written > last_reported_bytes {
                callback(DownloadProgress::Advanced(total_written));
            }
        }

        let synced = out.sync_data().await.map_err(|e| Error::IoAt {
            action: "write to file",
            path: part_path_for_write.clone(),
            source: e,
        });
        super::download_write::close_http_output(out, &part_path_for_write, synced).await?;
        if let Some(expected) = expected_size {
            if total_written > expected {
                compio::fs::remove_file(&part_path_for_write)
                    .await
                    .map_err(|source| Error::IoAt {
                        action: "remove file or directory",
                        path: part_path_for_write.clone(),
                        source,
                    })?;
            }
            if total_written != expected {
                return Err(Error::Message {
                    context: "Download error: ",
                    detail: format!(
                        "Downloaded size mismatch for {}: expected {}, got {}",
                        url_owned, expected, total_written
                    ),
                });
            }
        }

        let actual_hash = hasher.finalize();
        Ok::<(u64, ContentHash), Error>((total_written, actual_hash))
    }?;

    if actual_hash != *expected_hash {
        compio::fs::remove_file(&part_path)
            .await
            .map_err(|source| Error::IoAt {
                action: "remove file or directory",
                path: part_path.clone(),
                source,
            })?;
        return Err(Error::Message {
            context: "Download error: ",
            detail: format!(
                "{} mismatch: expected {}, got {}",
                expected_hash.algorithm_name(),
                expected_hash,
                actual_hash
            ),
        });
    }

    let expectation = ArtifactExpectation::new(logical_path, expected_hash.clone(), expected_size);
    let digest = ArtifactDigest::new(written, actual_hash);
    super::fs_ops::commit_observed_artifact(
        &part_path,
        dest,
        &expectation,
        ArtifactSource::Download,
        &digest,
    )
}

/// Stream one payload through the production HTTP writer, verify its size and
/// MD5, then remove the committed file immediately.
///
/// This is intentionally a small, opt-in live-test primitive. It proves CDN
/// transfer and direct writes without pretending to be a retained
/// install tree: callers must use a dedicated temporary root and must perform
/// any install, verify, repair, or hardlink assertions separately.
pub async fn download_and_discard(
    user_agent: &str,
    url: &str,
    logical_path: &str,
    expected_md5: &str,
    expected_size: u64,
    work_root: &Path,
    progress_buffer_bytes: usize,
) -> Result<StreamingDownloadReport> {
    compio::fs::create_dir_all(work_root)
        .await
        .map_err(|source| Error::IoAt {
            action: "create directory",
            path: work_root.to_path_buf(),
            source,
        })?;

    let destination = work_root.join("payload.bin");
    let started = Instant::now();
    let result = do_prepared_download(
        user_agent,
        url,
        &destination,
        &destination,
        logical_path,
        &ContentHash::md5(expected_md5)?,
        Some(expected_size),
        DownloadResumeState::new(0, ContentHash::md5(expected_md5)?.hasher()),
        progress_buffer_bytes,
        None::<fn(DownloadProgress)>,
    )
    .await;

    // A soak run must not accumulate payloads, including failed transfers.
    let _ = compio::fs::remove_file(&destination).await;

    let proof = result?;
    Ok(StreamingDownloadReport {
        bytes: proof.observed_size(),
        elapsed: started.elapsed(),
    })
}
