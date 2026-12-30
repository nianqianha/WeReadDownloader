//! Permissions for application-owned files and directories. A user-selected
//! output root can be shared. Only restrict it when we created it ourselves.
use std::{fs, io, path::Path};

pub fn plain_dir_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && crate::plain(&meta) => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "目录无效或经过文件系统链接：{}",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub fn prepare_output(path: &Path) -> io::Result<()> {
    let absolute = std::path::absolute(path)?;
    let mut missing = Vec::new();
    for directory in absolute.ancestors() {
        if !plain_dir_exists(directory)? {
            missing.push(directory);
        }
    }
    for directory in missing.into_iter().rev() {
        if let Err(e) = fs::create_dir(directory) {
            // A second process may have just created this directory.
            if e.kind() == io::ErrorKind::AlreadyExists && plain_dir_exists(directory)? {
                continue;
            }
            return Err(e);
        }
        if directory == absolute {
            if let Err(e) = restrict_access(directory, true) {
                // Do not let the next invocation reuse a failed setup as a
                // pre-existing shared root. Never recurse into this directory.
                let _ = fs::remove_dir(directory);
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Apply only to a new private file or a directory whose contents have been
/// checked. Windows propagates inheritable permissions to existing children.
pub fn restrict_access(path: &Path, directory: bool) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !crate::plain(&meta)
        || meta.is_dir() != directory
        || !directory && (!meta.is_file() || !crate::single_link(path)?)
    {
        return Err(io::Error::other("无法确认程序文件或目录的归属"));
    }
    set_permissions(path, directory)
}

#[cfg(unix)]
fn set_permissions(path: &Path, directory: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(if directory { 0o700 } else { 0o600 }),
    )
}

#[cfg(windows)]
fn set_permissions(path: &Path, directory: bool) -> io::Result<()> {
    use std::mem::size_of_val;
    use std::os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Security::{
            AddAccessAllowedAceEx,
            Authorization::{SetSecurityInfo, SE_FILE_OBJECT},
            GetTokenInformation, InitializeAcl, TokenUser, ACL_REVISION, CONTAINER_INHERIT_ACE,
            DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE, PROTECTED_DACL_SECURITY_INFORMATION,
            TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{
            FILE_ALL_ACCESS, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, READ_CONTROL, WRITE_DAC,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    // SetSecurityInfo reads the existing security descriptor before replacing
    // the DACL. Request READ_CONTROL even on a newly created, empty object.
    let file = fs::File::options()
        .access_mode(WRITE_DAC | READ_CONTROL | FILE_READ_ATTRIBUTES)
        .share_mode(3)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|err| io::Error::new(err.kind(), format!("打开目标设置权限失败。{err}")))?;
    let meta = file.metadata()?;
    if !crate::plain(&meta) || meta.is_dir() != directory {
        return Err(io::Error::other("设置权限时目标已改变"));
    }
    let flags = if directory {
        CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE
    } else {
        0
    };
    // Both structures are naturally aligned. The token buffer owns its SID
    // until AddAccessAllowedAceEx copies it into the ACL. The OS reports a
    // short buffer as failure without installing any partial permissions.
    let mut user = [0usize; 128];
    let mut entries = [0usize; 128];
    let acl = entries.as_mut_ptr().cast();
    let mut token = null_mut();
    let mut used = 0;
    // SAFETY: Each buffer has the advertised size and outlives the calls.
    // A successful OpenProcessToken transfers one handle to OwnedHandle.
    let result = unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut used,
        ) == 0
            || InitializeAcl(acl, size_of_val(&entries) as u32, ACL_REVISION) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        if AddAccessAllowedAceEx(acl, ACL_REVISION, flags, FILE_ALL_ACCESS, sid) == 0 {
            return Err(io::Error::last_os_error());
        }
        SetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            acl,
            null(),
        )
    };
    if result == 0 {
        Ok(())
    } else {
        let err = io::Error::from_raw_os_error(result as i32);
        Err(io::Error::new(
            err.kind(),
            format!("设置访问权限失败。{err}"),
        ))
    }
}

/// Restrict the empty temporary file before writing any private bytes.
pub fn write_private_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            prepare_output(parent)?;
        }
    }
    use std::io::Write;
    match fs::symlink_metadata(path) {
        Ok(meta) if !crate::plain(&meta) || !meta.is_file() || !crate::single_link(path)? => {
            return Err(io::Error::other("目标文件不是独立的普通文件"))
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("无效文件名"))?;
    let mut tmp = name.to_os_string();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(tmp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let written = restrict_access(&tmp, false)
        .and_then(|_| file.write_all(data))
        .and_then(|_| file.sync_all());
    drop(file);
    let result = written.and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
