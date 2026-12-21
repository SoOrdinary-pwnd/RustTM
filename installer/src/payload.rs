//! The files inside RustTM-Setup.exe (see build.rs), zlib-compressed.

const EXE: &[u8] = include_bytes!(env!("RTM_PAYLOAD_EXE"));
const DLL: &[u8] = include_bytes!(env!("RTM_PAYLOAD_DLL"));
const MSIX: &[u8] = include_bytes!(env!("RTM_PAYLOAD_MSIX"));
const CER: &[u8] = include_bytes!(env!("RTM_PAYLOAD_CER"));

pub const EXE_NAME: &str = "rusttm.exe";
pub const DLL_NAME: &str = "rusttm_shellext.dll";
pub const MSIX_NAME: &str = "RustTM.ContextMenu.msix";
pub const CER_NAME: &str = "RustTM.cer";

/// Setup was built with rusttm.exe inside.
pub fn has_app() -> bool {
    !EXE.is_empty()
}

/// Setup carries the Windows 11 right-click menu package.
pub fn has_modern_menu() -> bool {
    !DLL.is_empty() && !MSIX.is_empty() && !CER.is_empty()
}

/// (file name, compressed bytes) of everything to install.
pub fn files() -> Vec<(&'static str, &'static [u8])> {
    let mut v = vec![(EXE_NAME, EXE)];
    if has_modern_menu() {
        v.extend([(DLL_NAME, DLL), (MSIX_NAME, MSIX), (CER_NAME, CER)]);
    }
    v
}

pub fn unpack(packed: &[u8]) -> Result<Vec<u8>, String> {
    miniz_oxide::inflate::decompress_to_vec_zlib(packed).map_err(|e| format!("The setup file is damaged ({e:?}). Download it again."))
}
