//! Isolated `cdylib` hot-reload loader (`mycelium-loader`, `ARCH-1`, `HOT-1`, `HOT-3`).
//!
//! This is the sole crate in the Mycelium workspace permitted to opt out of
//! `unsafe_code = "forbid"` (`ARCH-1`). It sets `unsafe_code = "deny"` and confines
//! `#[allow(unsafe_code)]` to the single private [`load_verified_dylib`] helper
//! behind `#[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]`.

#[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]
use std::collections::VecDeque;
use std::fmt;
use std::path::{Path, PathBuf};

pub use mycelium_api;
pub use mycelium_api::{LogicModuleHeader, LogicVTable};

/// Maximum number of retired `cdylib` handles kept parked before unloading (`HOT-3`).
///
/// Keeping recent generations mapped ensures stack traces and instruction pointers
/// captured shortly before or during a reload remain valid for symbolication.
pub const MAX_PARKED_LIBRARIES: usize = 4;

/// C symbol name exported by [`export_dylib_entry!`] for the `#[repr(C)]` ABI handshake header.
pub const SYMBOL_LOGIC_HEADER: &str = "mycelium_logic_header";
/// C symbol name exported by [`export_dylib_entry!`] for the gameplay [`LogicVTable`].
pub const SYMBOL_LOGIC_VTABLE: &str = "mycelium_logic_vtable";

/// Errors returned by [`LogicLoader`] during `cdylib` loading or ABI verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoaderError {
    /// Hot-reloading was attempted without the `dev-hot` feature or on `wasm32`.
    HotReloadDisabled,
    /// The OS dynamic loader failed to open the candidate `cdylib`.
    LoadFailed { path: PathBuf, reason: String },
    /// A required C-ABI entry symbol could not be resolved in the candidate `cdylib`.
    SymbolNotFound {
        symbol: &'static str,
        reason: String,
    },
    /// An exported C-ABI symbol returned a null or unaligned pointer.
    InvalidSymbolPointer { symbol: &'static str },
    /// The candidate [`LogicModuleHeader`] failed ABI/compiler/engine compatibility checks (`HOT-3`).
    AbiMismatch(String),
}

impl fmt::Display for LoaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HotReloadDisabled => {
                write!(f, "cdylib hot-reload is disabled (requires native dev-hot)")
            }
            Self::LoadFailed { path, reason } => {
                write!(f, "failed to load dylib '{}': {reason}", path.display())
            }
            Self::SymbolNotFound { symbol, reason } => {
                write!(f, "missing dylib symbol '{symbol}': {reason}")
            }
            Self::InvalidSymbolPointer { symbol } => {
                write!(
                    f,
                    "dylib symbol '{symbol}' returned a null or misaligned pointer"
                )
            }
            Self::AbiMismatch(reason) => write!(f, "logic module ABI mismatch: {reason}"),
        }
    }
}

impl std::error::Error for LoaderError {}

/// Exports the two C-ABI entry symbols required by [`LogicLoader`] from a game's thin
/// `cdylib` wrapper crate (`crates/game-logic-dylib/src/lib.rs`, `HOT-1`).
///
/// The game's core `crates/game-logic` crate keeps `#![forbid(unsafe_code)]`, while the
/// wrapper crate uses `#![deny(unsafe_code)]` so Rust 2024's `#[unsafe(no_mangle)]`
/// attributes can expand with localized `#[allow(unsafe_code)]`.
#[macro_export]
macro_rules! export_dylib_entry {
    ($($logic:ident)::+) => {
        #[allow(unsafe_code)]
        #[unsafe(no_mangle)]
        pub extern "C" fn mycelium_logic_header() -> *const $crate::LogicModuleHeader {
            &$($logic)::+::MYCELIUM_HEADER
        }

        #[allow(unsafe_code)]
        #[unsafe(no_mangle)]
        pub extern "C" fn mycelium_logic_vtable() -> *const $crate::LogicVTable {
            $($logic)::+::logic_vtable()
        }
    };
}

/// Dual-linkage holder for the active gameplay [`LogicVTable`] (`HOT-1`, `HOT-3`).
///
/// Starts from a statically linked `&'static LogicVTable` (`generation() == 0`) on all targets
/// (`release`, `server`, `wasm32`, and initial `dev-hot` startup). In native `dev-hot` builds,
/// [`LogicLoader::swap_dylib`] loads verified epoch-numbered `cdylib` generations and parks up to
/// [`MAX_PARKED_LIBRARIES`] retired handles before unloading the oldest.
#[derive(Clone, Debug)]
pub struct LogicLoader {
    active_vtable: &'static LogicVTable,
    expected_header: LogicModuleHeader,
    generation: u64,
    #[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]
    active_lib: Option<std::sync::Arc<libloading::Library>>,
    #[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]
    parked_libs: VecDeque<std::sync::Arc<libloading::Library>>,
}

impl LogicLoader {
    /// Creates a [`LogicLoader`] backed by a statically linked [`LogicVTable`] at generation `0`.
    #[must_use]
    pub fn from_static(vtable: &'static LogicVTable) -> Self {
        Self {
            active_vtable: vtable,
            expected_header: vtable.header,
            generation: 0,
            #[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]
            active_lib: None,
            #[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]
            parked_libs: VecDeque::new(),
        }
    }

    /// Pin only the active generation for an isolated simulation. Retiring
    /// the host's parked handle must not unload code still running there.
    #[must_use]
    pub fn snapshot(&self) -> Self {
        Self {
            generation: self.generation,
            #[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]
            active_lib: self.active_lib.clone(),
            ..Self::from_static(self.active_vtable)
        }
    }

    /// Returns the currently active gameplay [`LogicVTable`].
    #[must_use]
    pub fn active_vtable(&self) -> &'static LogicVTable {
        self.active_vtable
    }

    /// Returns the [`LogicModuleHeader`] required from candidate hot-reloaded `cdylib`s.
    #[must_use]
    pub fn expected_header(&self) -> &LogicModuleHeader {
        &self.expected_header
    }

    /// Returns the active module generation (`0` for the initial static vtable).
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the number of retired `cdylib` handles currently parked (`<= MAX_PARKED_LIBRARIES`).
    #[must_use]
    pub fn parked_count(&self) -> usize {
        #[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]
        {
            self.parked_libs.len()
        }
        #[cfg(not(all(feature = "dev-hot", not(target_arch = "wasm32"))))]
        {
            0
        }
    }

    /// Returns `true` when compiled on a native target with `dev-hot` enabled.
    #[must_use]
    pub const fn is_hot_reload_supported() -> bool {
        cfg!(all(feature = "dev-hot", not(target_arch = "wasm32")))
    }

    /// Loads and verifies a new `cdylib` generation, swapping it in as the active [`LogicVTable`].
    ///
    /// On verification or load failure, the previously active vtable and generation remain untouched.
    /// When `dev-hot` is disabled or on `wasm32`, returns [`LoaderError::HotReloadDisabled`].
    pub fn swap_dylib(
        &mut self,
        generation: u64,
        path: &Path,
    ) -> Result<&'static LogicVTable, LoaderError> {
        #[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]
        {
            let (new_lib, new_vtable) = load_verified_dylib(path, &self.expected_header)?;
            if let Some(retired) = self.active_lib.replace(std::sync::Arc::new(new_lib)) {
                self.parked_libs.push_back(retired);
                while self.parked_libs.len() > MAX_PARKED_LIBRARIES {
                    self.parked_libs.pop_front();
                }
            }
            self.active_vtable = new_vtable;
            self.generation = generation;
            Ok(new_vtable)
        }
        #[cfg(not(all(feature = "dev-hot", not(target_arch = "wasm32"))))]
        {
            let _ = (generation, path);
            Err(LoaderError::HotReloadDisabled)
        }
    }
}

#[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]
#[allow(unsafe_code)]
fn load_verified_dylib(
    path: &Path,
    expected_header: &LogicModuleHeader,
) -> Result<(libloading::Library, &'static LogicVTable), LoaderError> {
    type HeaderFn = unsafe extern "C" fn() -> *const LogicModuleHeader;
    type VTableFn = unsafe extern "C" fn() -> *const LogicVTable;
    let map_sym_err = |sym, err: libloading::Error| LoaderError::SymbolNotFound {
        symbol: sym,
        reason: err.to_string(),
    };
    // SAFETY: Invokes OS `dlopen`/`LoadLibrary` on `path`; ABI handshake is checked before vtable use.
    let lib = unsafe { libloading::Library::new(path) }.map_err(|e| LoaderError::LoadFailed {
        path: path.to_path_buf(),
        reason: e.to_string(),
    })?;
    // SAFETY: `mycelium_logic_header` is a no-arg `extern "C"` fn returning `*const LogicModuleHeader`.
    let header_sym = unsafe { lib.get::<HeaderFn>(b"mycelium_logic_header\0") }
        .map_err(|e| map_sym_err(SYMBOL_LOGIC_HEADER, e))?;
    // SAFETY: Handshake symbol returns a pointer to static `#[repr(C)]` `LogicModuleHeader` in `lib`.
    let header_ptr = unsafe { header_sym() };
    if header_ptr.is_null() || !header_ptr.is_aligned() {
        return Err(LoaderError::InvalidSymbolPointer {
            symbol: SYMBOL_LOGIC_HEADER,
        });
    }
    // SAFETY: `header_ptr` is non-null, aligned, and points to `#[repr(C)]` `LogicModuleHeader`.
    let candidate_header = unsafe { *header_ptr };
    candidate_header
        .verify_compatible(expected_header)
        .map_err(LoaderError::AbiMismatch)?;
    // SAFETY: Magic, ABI, rustc, and engine hashes matched; safe to resolve `mycelium_logic_vtable`.
    let vtable_sym = unsafe { lib.get::<VTableFn>(b"mycelium_logic_vtable\0") }
        .map_err(|e| map_sym_err(SYMBOL_LOGIC_VTABLE, e))?;
    // SAFETY: Returns a pointer to the dylib's static `LogicVTable` with matching ABI/compiler layout.
    let vtable_ptr = unsafe { vtable_sym() };
    if vtable_ptr.is_null() || !vtable_ptr.is_aligned() {
        return Err(LoaderError::InvalidSymbolPointer {
            symbol: SYMBOL_LOGIC_VTABLE,
        });
    }
    // SAFETY: `LogicLoader` owns `lib` in `active_lib` (and parks retired handles) while `vtable` is active.
    Ok((lib, unsafe { &*vtable_ptr }))
}

#[cfg(test)]
mod tests {
    use super::*;

    static STATIC_VTABLE: LogicVTable = LogicVTable {
        header: LogicModuleHeader::current(),
        components: &[],
        events: &[],
        tuners: &[],
        intents: &[],
        systems: &[],
        procgen_stages: &[],
        procedural_models: None,
        probes: &[],
    };

    #[test]
    fn from_static_starts_at_generation_zero_with_zero_parked() {
        let loader = LogicLoader::from_static(&STATIC_VTABLE);
        assert_eq!(loader.generation(), 0);
        assert_eq!(loader.parked_count(), 0);
        assert_eq!(loader.expected_header(), &LogicModuleHeader::current());
        assert!(std::ptr::eq(loader.active_vtable(), &STATIC_VTABLE));
    }

    #[cfg(not(all(feature = "dev-hot", not(target_arch = "wasm32"))))]
    #[test]
    fn swap_dylib_returns_hot_reload_disabled_without_dev_hot() {
        let mut loader = LogicLoader::from_static(&STATIC_VTABLE);
        assert!(!LogicLoader::is_hot_reload_supported());
        let err = loader
            .swap_dylib(1, Path::new("nonexistent.dylib"))
            .unwrap_err();
        assert_eq!(err, LoaderError::HotReloadDisabled);
        assert_eq!(loader.generation(), 0);
        assert_eq!(loader.parked_count(), 0);
    }

    #[test]
    fn header_mismatch_reports_specific_diagnostics() {
        let host = LogicModuleHeader::current();

        let mut bad_magic = host;
        bad_magic.magic = 0xDEAD_BEEF;
        let err = bad_magic.verify_compatible(&host).unwrap_err();
        assert!(err.contains("magic"), "unexpected error: {err}");

        let mut bad_abi = host;
        bad_abi.abi_version = host.abi_version.wrapping_add(1);
        let err = bad_abi.verify_compatible(&host).unwrap_err();
        assert!(err.contains("ABI version"), "unexpected error: {err}");

        let mut bad_rustc = host;
        bad_rustc.rustc_version_hash ^= 1;
        let err = bad_rustc.verify_compatible(&host).unwrap_err();
        assert!(err.contains("rustc"), "unexpected error: {err}");

        let mut bad_api = host;
        bad_api.engine_api_hash[0] ^= 0xFF;
        let err = bad_api.verify_compatible(&host).unwrap_err();
        assert!(err.contains("engine_api_hash"), "unexpected error: {err}");
    }

    #[test]
    fn loader_error_display_is_human_readable() {
        let e = LoaderError::AbiMismatch("ABI version mismatch".into());
        assert!(e.to_string().contains("ABI version mismatch"));
        assert!(
            LoaderError::HotReloadDisabled
                .to_string()
                .contains("dev-hot")
        );
        let ptr_err = LoaderError::InvalidSymbolPointer {
            symbol: SYMBOL_LOGIC_HEADER,
        };
        assert!(ptr_err.to_string().contains(SYMBOL_LOGIC_HEADER));
    }
}
