//! Narrow, audited Win32 file-identity, NTFS/ReFS `ChangeTime`, and atomic-replace helpers.
//!
//! All Win32 handles are immediately wrapped in `OwnedHandle` (RAII).
//! Callers in `aer-cli` remain 100% `#![forbid(unsafe_code)]`.

use std::{
    collections::HashMap,
    ffi::c_void,
    io,
    mem::{MaybeUninit, size_of},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
    sync::{Mutex, OnceLock},
    thread,
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, GetLastError, INVALID_HANDLE_VALUE,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_STANDARD_INFO, FileBasicInfo, FileIdInfo, FileStandardInfo,
        GetFileInformationByHandleEx, GetVolumeInformationByHandleW, MOVEFILE_REPLACE_EXISTING,
        MOVEFILE_WRITE_THROUGH, MoveFileExW, OPEN_EXISTING,
    },
};

/// 100-nanosecond ticks between 1601-01-01 (Windows FILETIME epoch) and 1970-01-01 (Unix epoch).
const WINDOWS_TO_UNIX_EPOCH_100NS: i64 = 116_444_736_000_000_000;

/// Handle-backed Windows file identity and metadata change stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsFileStamp {
    pub volume_serial: u64,
    pub file_id_lo: u64,
    pub file_id_hi: u64,
    pub change_time_100ns: i64,
    pub last_write_time_100ns: i64,
    pub file_size: u64,
    pub file_attributes: u32,
    /// `true` ONLY when the backing volume is confirmed to be NTFS or ReFS,
    /// `FileIdInfo` succeeded, and `change_time_100ns > 0`.
    /// On FAT32, exFAT, SMB/unknown volumes, or query errors this is `false`,
    /// signaling strict callers to read content directly instead of pruning.
    pub change_time_reliable: bool,
}

impl WindowsFileStamp {
    /// Convert NTFS `ChangeTime` (100ns since 1601-01-01) to Unix epoch nanoseconds.
    #[inline]
    pub fn change_time_unix_ns(&self) -> i128 {
        i128::from(
            self.change_time_100ns
                .saturating_sub(WINDOWS_TO_UNIX_EPOCH_100NS),
        ) * 100
    }

    /// Convert `LastWriteTime` (100ns since 1601-01-01) to Unix epoch nanoseconds.
    #[inline]
    pub fn last_write_unix_ns(&self) -> u128 {
        let diff = self.last_write_time_100ns - WINDOWS_TO_UNIX_EPOCH_100NS;
        if diff <= 0 { 0 } else { (diff as u128) * 100 }
    }
}

fn to_wide_null(path: &Path) -> Vec<u16> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    wide
}

fn volume_supports_reliable_change_time(
    raw_handle: windows_sys::Win32::Foundation::HANDLE,
    volume_serial: u64,
) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<u64, bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if volume_serial != 0
        && let Ok(guard) = cache.lock()
        && let Some(&cached) = guard.get(&volume_serial)
    {
        return cached;
    }

    let mut fs_name = [0u16; 64];
    // SAFETY: `raw_handle` is a valid open file handle; output buffers and lengths are valid.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            raw_handle,
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    let reliable = if ok != 0 {
        let nul = fs_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(fs_name.len());
        let name = String::from_utf16_lossy(&fs_name[..nul]);
        name.eq_ignore_ascii_case("NTFS") || name.eq_ignore_ascii_case("ReFS")
    } else {
        false
    };

    if volume_serial != 0
        && let Ok(mut guard) = cache.lock()
        && guard.len() < 128
    {
        guard.insert(volume_serial, reliable);
    }
    reliable
}

fn query_open_handle(
    raw_handle: windows_sys::Win32::Foundation::HANDLE,
) -> Option<WindowsFileStamp> {
    let mut basic = MaybeUninit::<FILE_BASIC_INFO>::zeroed();
    // SAFETY: `raw_handle` is valid and `basic` has exact size `size_of::<FILE_BASIC_INFO>()`.
    let ok_basic = unsafe {
        GetFileInformationByHandleEx(
            raw_handle,
            FileBasicInfo,
            basic.as_mut_ptr().cast::<c_void>(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok_basic == 0 {
        return None;
    }
    // SAFETY: `GetFileInformationByHandleEx` succeeded and initialized `basic`.
    let basic = unsafe { basic.assume_init() };

    let mut std_info = MaybeUninit::<FILE_STANDARD_INFO>::zeroed();
    // SAFETY: `raw_handle` is valid and `std_info` has exact size `size_of::<FILE_STANDARD_INFO>()`.
    let ok_std = unsafe {
        GetFileInformationByHandleEx(
            raw_handle,
            FileStandardInfo,
            std_info.as_mut_ptr().cast::<c_void>(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    if ok_std == 0 {
        return None;
    }
    // SAFETY: `GetFileInformationByHandleEx` succeeded and initialized `std_info`.
    let std_info = unsafe { std_info.assume_init() };

    let mut id_info = MaybeUninit::<FILE_ID_INFO>::zeroed();
    // SAFETY: `raw_handle` is valid and `id_info` has exact size `size_of::<FILE_ID_INFO>()`.
    let ok_id = unsafe {
        GetFileInformationByHandleEx(
            raw_handle,
            FileIdInfo,
            id_info.as_mut_ptr().cast::<c_void>(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    let (volume_serial, file_id_lo, file_id_hi, has_id) = if ok_id != 0 {
        // SAFETY: `GetFileInformationByHandleEx` succeeded and initialized `id_info`.
        let id = unsafe { id_info.assume_init() };
        let raw_id = id.FileId.Identifier;
        let lo = u64::from_le_bytes(raw_id[0..8].try_into().unwrap_or([0; 8]));
        let hi = u64::from_le_bytes(raw_id[8..16].try_into().unwrap_or([0; 8]));
        (
            id.VolumeSerialNumber,
            lo,
            hi,
            id.VolumeSerialNumber != 0 && (lo != 0 || hi != 0),
        )
    } else {
        (0, 0, 0, false)
    };

    let change_time_reliable = has_id
        && basic.ChangeTime > 0
        && volume_supports_reliable_change_time(raw_handle, volume_serial);

    Some(WindowsFileStamp {
        volume_serial,
        file_id_lo,
        file_id_hi,
        change_time_100ns: basic.ChangeTime,
        last_write_time_100ns: basic.LastWriteTime,
        file_size: std_info.EndOfFile.max(0) as u64,
        file_attributes: basic.FileAttributes,
        change_time_reliable,
    })
}

/// Query handle-based file identity and NTFS/ReFS `ChangeTime` directly from an
/// already-open `std::fs::File` handle (eliminates a redundant `CreateFileW` syscall).
pub fn query_file_change_stamp_from_file(file: &std::fs::File) -> Option<WindowsFileStamp> {
    query_open_handle(file.as_raw_handle())
}

/// Query handle-based file identity, NTFS/ReFS `ChangeTime`, `LastWriteTime`,
/// `EndOfFile`, and filesystem capability without opening the file's data stream.
pub fn query_file_change_stamp(path: &Path) -> Option<WindowsFileStamp> {
    let wide = to_wide_null(path);
    // SAFETY: `wide` is NUL-terminated UTF-16; returned handle is checked against
    // `INVALID_HANDLE_VALUE` before wrapping in `OwnedHandle`.
    let raw_handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if raw_handle == INVALID_HANDLE_VALUE || raw_handle.is_null() {
        return None;
    }
    // SAFETY: `raw_handle` is a newly created valid Win32 handle owned exclusively here.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw_handle) };
    query_open_handle(handle.as_raw_handle())
}

/// Atomically replace `dst` with `src` using `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`.
///
/// Unlike delete-then-rename, concurrent readers never observe a missing destination
/// file between unlink and rename. Retries briefly on transient sharing violations.
pub fn atomic_replace_file(src: &Path, dst: &Path) -> io::Result<()> {
    let wide_src = to_wide_null(src);
    let wide_dst = to_wide_null(dst);

    for attempt in 0..4u32 {
        // SAFETY: Both paths are NUL-terminated UTF-16 slices valid for the duration of the call.
        let ok = unsafe {
            MoveFileExW(
                wide_src.as_ptr(),
                wide_dst.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        // SAFETY: Reading thread-local Win32 last error immediately after failure.
        let err_code = unsafe { GetLastError() };
        if (err_code == ERROR_ACCESS_DENIED || err_code == ERROR_SHARING_VIOLATION) && attempt < 3 {
            thread::sleep(Duration::from_millis(1u64 << attempt));
            continue;
        }
        return Err(io::Error::from_raw_os_error(err_code as i32));
    }
    Err(io::Error::other("atomic_replace_file failed after retries"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, File},
        io::Write,
        time::SystemTime,
    };

    #[test]
    fn ntfs_change_time_detects_same_size_edit_with_restored_old_mtime() {
        let dir = std::env::temp_dir().join(format!("aer-win-fid-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let file_path = dir.join("sample.txt");
        let old_mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);

        {
            let mut f = File::create(&file_path).expect("create");
            f.write_all(b"aaaa_1111_bbbb").expect("write1");
            f.set_modified(old_mtime).expect("set_modified1");
        }
        let s1 = query_file_change_stamp(&file_path).expect("stamp1");
        assert!(s1.change_time_reliable, "expected NTFS/ReFS reliable stamp");
        assert_eq!(s1.file_size, 14);

        // Sleep 20ms so NTFS ChangeTime tick advances distinctly, then overwrite with
        // identical byte length and restore the exact same historical LastWriteTime.
        thread::sleep(Duration::from_millis(20));
        {
            let mut f = File::create(&file_path).expect("reopen");
            f.write_all(b"xxxx_9999_yyyy").expect("write2");
            f.set_modified(old_mtime).expect("set_modified2");
        }
        let s2 = query_file_change_stamp(&file_path).expect("stamp2");
        assert_eq!(s1.file_size, s2.file_size);
        assert_eq!(s1.last_write_time_100ns, s2.last_write_time_100ns);
        assert_ne!(
            s1.change_time_100ns, s2.change_time_100ns,
            "NTFS ChangeTime MUST advance on same-size overwrite with restored old mtime"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_replace_overwrites_existing_destination() {
        let dir = std::env::temp_dir().join(format!("aer-win-replace-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let src = dir.join("tmp.bin");
        let dst = dir.join("dst.bin");
        fs::write(&dst, b"old-data").expect("write dst");
        fs::write(&src, b"new-data-v2").expect("write src");

        atomic_replace_file(&src, &dst).expect("atomic replace");
        assert!(!src.exists());
        assert_eq!(fs::read(&dst).expect("read dst"), b"new-data-v2");

        let _ = fs::remove_dir_all(&dir);
    }
}
