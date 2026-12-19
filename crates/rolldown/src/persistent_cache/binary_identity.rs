//! The content hash of the native binary that holds the running Rolldown code: the `.node` file
//! of the binding, or the executable when Rolldown is linked into it. See
//! `internal-docs/persistent-cache/implementation.md`.

use std::{fs::File, io::Read as _, path::Path, sync::OnceLock};

use xxhash_rust::xxh3::Xxh3Default;

/// Computed once per process. `None` when the code has no file, as on wasm, or when the file
/// cannot be read.
pub fn binary_identity() -> Option<u128> {
  static IDENTITY: OnceLock<Option<u128>> = OnceLock::new();
  *IDENTITY.get_or_init(|| hash_file(&binary_path()?).ok())
}

/// Reads the file in parts, so a large debug binary is not held in memory at once.
pub fn hash_file(path: &Path) -> std::io::Result<u128> {
  let mut file = File::open(path)?;
  let mut hasher = Xxh3Default::new();
  let mut buffer = vec![0; 1 << 20];
  loop {
    match file.read(&mut buffer) {
      Ok(0) => return Ok(hasher.digest128()),
      Ok(n) => hasher.update(&buffer[..n]),
      Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
      Err(err) => return Err(err),
    }
  }
}

/// Its address is in the binary that holds this code.
#[cfg(any(unix, windows))]
static MARKER: u8 = 0;

#[cfg(unix)]
fn binary_path() -> Option<std::path::PathBuf> {
  use std::{ffi::CStr, os::unix::ffi::OsStrExt as _};

  let mut info = std::mem::MaybeUninit::<libc::Dl_info>::zeroed();
  // SAFETY: `dladdr` only writes to `info`, and it fills `info` when it returns non-zero.
  let info = unsafe {
    if libc::dladdr(std::ptr::addr_of!(MARKER).cast(), info.as_mut_ptr()) == 0 {
      return None;
    }
    info.assume_init()
  };
  if info.dli_fname.is_null() {
    return None;
  }
  // SAFETY: `dli_fname` is a NUL-terminated string that lives as long as the loaded binary.
  let name = unsafe { CStr::from_ptr(info.dli_fname) };
  if name.is_empty() {
    return std::env::current_exe().ok();
  }
  Some(std::ffi::OsStr::from_bytes(name.to_bytes()).into())
}

#[cfg(windows)]
fn binary_path() -> Option<std::path::PathBuf> {
  use std::os::windows::ffi::OsStringExt as _;

  use windows_sys::Win32::{
    Foundation::HMODULE,
    System::LibraryLoader::{
      GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
      GetModuleFileNameW, GetModuleHandleExW,
    },
  };

  // The longest path that Windows allows.
  const MAX_LEN: u32 = 32_768;

  let mut module: HMODULE = std::ptr::null_mut();
  // SAFETY: With `FROM_ADDRESS`, the name argument is an address in the module. With
  // `UNCHANGED_REFCOUNT`, the handle needs no `FreeLibrary`.
  let found = unsafe {
    GetModuleHandleExW(
      GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
      std::ptr::addr_of!(MARKER).cast(),
      &raw mut module,
    )
  };
  if found == 0 {
    return None;
  }
  let mut buffer = vec![0u16; MAX_LEN as usize];
  // SAFETY: `buffer` holds `MAX_LEN` elements.
  let len = unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), MAX_LEN) };
  // A length of `MAX_LEN` means the path was cut off.
  if len == 0 || len >= MAX_LEN {
    return None;
  }
  Some(std::ffi::OsString::from_wide(&buffer[..len as usize]).into())
}

#[cfg(not(any(unix, windows)))]
fn binary_path() -> Option<std::path::PathBuf> {
  None
}

#[cfg(test)]
mod tests {
  use super::hash_file;

  #[test]
  #[cfg(any(unix, windows))]
  fn the_identity_is_present_and_stable_in_a_process() {
    let first = super::binary_identity();
    assert!(first.is_some());
    assert_eq!(super::binary_identity(), first);
  }

  #[test]
  fn files_with_different_bytes_get_different_hashes() {
    let dir = std::env::temp_dir().join(format!("rolldown-binary-identity-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.node");
    let b = dir.join("b.node");
    let c = dir.join("c.node");
    // Larger than one read, so the parts are joined in order.
    let bytes = (0..3 << 20).map(|i: u32| (i % 251) as u8).collect::<Vec<_>>();
    std::fs::write(&a, &bytes).unwrap();
    std::fs::write(&b, &bytes).unwrap();
    let mut changed = bytes;
    *changed.last_mut().unwrap() ^= 1;
    std::fs::write(&c, &changed).unwrap();

    assert_eq!(hash_file(&a).unwrap(), hash_file(&b).unwrap());
    assert_ne!(hash_file(&a).unwrap(), hash_file(&c).unwrap());
    std::fs::remove_dir_all(&dir).unwrap();
  }
}
