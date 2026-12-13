use mycelium_api::{LogicModuleHeader, LogicVTable};
use mycelium_loader::{LoaderError, LogicLoader};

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

#[cfg(not(all(feature = "dev-hot", not(target_arch = "wasm32"))))]
#[test]
fn hot_reload_is_rejected_without_dev_hot() {
    use std::path::Path;

    let mut loader = LogicLoader::from_static(&STATIC_VTABLE);
    assert_eq!(loader.generation(), 0);
    assert_eq!(loader.parked_count(), 0);
    assert_eq!(
        loader
            .swap_dylib(1, Path::new("missing.dylib"))
            .unwrap_err(),
        LoaderError::HotReloadDisabled
    );
    assert_eq!(loader.generation(), 0);
}

#[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]
mod dev_hot_tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    use mycelium_api::{
        BlobId, ComponentId, EntityFlags, EntityId, SimRole, SymbolId, SystemCtx, WorldHost,
    };
    use mycelium_loader::{MAX_PARKED_LIBRARIES, SYMBOL_LOGIC_HEADER};

    use super::*;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!(
                "mycelium_loader_{tag}_{}_{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct MockWorldHost {
        symbols: Vec<String>,
    }

    impl WorldHost for MockWorldHost {
        fn tick(&self) -> u64 {
            1
        }
        fn dt_f64(&self) -> f64 {
            1.0 / 60.0
        }
        fn fixed_dt(&self) -> f32 {
            1.0 / 60.0
        }
        fn role(&self) -> SimRole {
            SimRole::Standalone
        }
        fn random_u64(&mut self) -> u64 {
            0
        }
        fn is_alive(&self, _entity: EntityId) -> bool {
            false
        }
        fn entity_flags(&self, _entity: EntityId) -> Option<EntityFlags> {
            None
        }
        fn component_id_by_slug(&self, _slug: &str) -> Option<ComponentId> {
            None
        }
        fn read_component_raw(
            &self,
            _entity: EntityId,
            _comp: ComponentId,
            _out: &mut [u8],
        ) -> bool {
            false
        }
        fn for_each_read_pages(
            &self,
            _required: &[ComponentId],
            _without: &[ComponentId],
            _visit: &mut dyn FnMut(&[EntityId], &[&[u8]]),
        ) {
        }
        fn for_each_write_single_pages(
            &mut self,
            _write_comp: ComponentId,
            _read_comps: &[ComponentId],
            _without: &[ComponentId],
            _visit: &mut dyn FnMut(&[EntityId], &mut [u8], &[&[u8]]),
        ) {
        }
        fn reserve_entity(&mut self) -> EntityId {
            EntityId::new(1, 1).expect("valid entity id")
        }
        fn queue_spawn(
            &mut self,
            _entity: EntityId,
            _parent: Option<EntityId>,
            _flags: EntityFlags,
            _name: SymbolId,
        ) {
        }
        fn queue_despawn(&mut self, _entity: EntityId) {}
        fn queue_insert_raw(&mut self, _entity: EntityId, _comp: ComponentId, _bytes: &[u8]) {}
        fn queue_remove(&mut self, _entity: EntityId, _comp: ComponentId) {}
        fn emit_event_raw(&mut self, _event_slug_hash: u64, _bytes: &[u8]) {}
        fn read_events_raw(&self, _event_slug_hash: u64, _visit: &mut dyn FnMut(&[u8])) {}
        fn read_tuner_raw(&self, _slug_hash: u64, _out: &mut [u8]) -> bool {
            false
        }
        fn write_tuner_raw(&mut self, _slug_hash: u64, _bytes: &[u8]) -> bool {
            false
        }
        fn intern_symbol(&mut self, text: &str) -> SymbolId {
            self.symbols.push(text.to_string());
            SymbolId::EMPTY
        }
        fn resolve_symbol(&self, _id: SymbolId) -> Option<&str> {
            None
        }
        fn alloc_blob(&mut self, _bytes: &[u8]) -> BlobId {
            BlobId::default()
        }
        fn read_blob(&self, _id: BlobId) -> Option<&[u8]> {
            None
        }
        fn players(&self) -> &[u32] {
            &[]
        }
        fn action_held(&self, _player: u32, _action_hash: u64) -> bool {
            false
        }
        fn action_value(&self, _player: u32, _action_hash: u64) -> f32 {
            0.0
        }
        fn set_bot_action(&mut self, _player: u32, _action: &str, _held: bool, _value: f32) {}
    }

    fn newest_rlib(deps_dir: &Path, prefix: &str) -> PathBuf {
        let mut candidates: Vec<(SystemTime, PathBuf)> = fs::read_dir(deps_dir)
            .expect("read deps dir")
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let path = entry.path();
                let name = path.file_name()?.to_str()?;
                if name.starts_with(prefix) && name.ends_with(".rlib") {
                    let modified = entry.metadata().ok()?.modified().ok()?;
                    Some((modified, path))
                } else {
                    None
                }
            })
            .collect();
        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        candidates
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("missing {prefix}*.rlib in {}", deps_dir.display()))
            .1
    }

    fn dylib_filename(stem: &str) -> String {
        format!(
            "{}{stem}{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        )
    }

    fn compile_cdylib(dir: &Path, stem: &str, source: &str, with_mycelium_deps: bool) -> PathBuf {
        let src_path = dir.join(format!("{stem}.rs"));
        let out_path = dir.join(dylib_filename(stem));
        fs::write(&src_path, source).expect("write temp dylib source");

        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let mut cmd = Command::new(rustc);
        cmd.arg("--edition")
            .arg("2024")
            .arg("--crate-type")
            .arg("cdylib")
            .arg("--crate-name")
            .arg(stem);

        if with_mycelium_deps {
            let exe = std::env::current_exe().expect("current_exe");
            let deps_dir = exe.parent().expect("deps dir");
            let loader_rlib = newest_rlib(deps_dir, "libmycelium_loader-");
            cmd.arg("-L")
                .arg(format!("dependency={}", deps_dir.display()))
                .arg("--extern")
                .arg(format!("mycelium_loader={}", loader_rlib.display()));
        }

        let output = cmd
            .arg(&src_path)
            .arg("-o")
            .arg(&out_path)
            .output()
            .expect("invoke rustc");
        assert!(
            output.status.success(),
            "rustc failed for {stem}:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        out_path
    }

    fn logic_dylib_source(sys_slug: &str, marker: &str) -> String {
        format!(
            r#"#![deny(unsafe_code)]
use mycelium_loader::mycelium_api;

mod logic {{
    use super::mycelium_api::prelude::*;

    fn step(ctx: &mut SystemCtx<'_>) {{
        ctx.intern_symbol({marker:?});
    }}

    export_game!(
        components: [],
        events: [],
        tuners: [],
        systems: [SystemDescriptor::new({sys_slug:?}, step)],
        procgen: [],
        probes: [],
    );
}}

mycelium_loader::export_dylib_entry!(logic);
"#
        )
    }

    #[test]
    fn swaps_compiled_cdylib_generations_rejects_bad_headers_and_parks_handles() {
        let tmp = TempDirGuard::new("e2e");
        let gen1_path = compile_cdylib(
            tmp.path(),
            "game_logic_gen1",
            &logic_dylib_source("gen1_sys", "gen1_executed"),
            true,
        );
        let gen2_path = compile_cdylib(
            tmp.path(),
            "game_logic_gen2",
            &logic_dylib_source("gen2_sys", "gen2_executed"),
            true,
        );

        let bad_header_src = r#"
use mycelium_loader::mycelium_api::{LogicModuleHeader, LogicVTable};

static BAD_HEADER: LogicModuleHeader = LogicModuleHeader {
    abi_version: 9999,
    ..LogicModuleHeader::current()
};

#[unsafe(no_mangle)]
pub extern "C" fn mycelium_logic_header() -> *const LogicModuleHeader {
    &BAD_HEADER
}

#[unsafe(no_mangle)]
pub extern "C" fn mycelium_logic_vtable() -> *const LogicVTable {
    std::ptr::null()
}
"#;
        let bad_header_path = compile_cdylib(tmp.path(), "bad_header", bad_header_src, true);
        let missing_sym_path = compile_cdylib(tmp.path(), "missing_sym", "", false);

        let mut loader = LogicLoader::from_static(&STATIC_VTABLE);
        let mut host = MockWorldHost::default();

        // Generation 1 swap and execution
        let v1 = loader.swap_dylib(1, &gen1_path).expect("load gen1");
        assert_eq!(loader.generation(), 1);
        assert_eq!(loader.parked_count(), 0);
        assert_eq!(v1.systems.len(), 1);
        assert_eq!(v1.systems[0].slug, "gen1_sys");
        (v1.systems[0].run)(&mut SystemCtx::new(&mut host));
        assert_eq!(host.symbols, vec!["gen1_executed"]);

        let worker_logic = loader.snapshot();

        // Generation 2 swap retires gen1 into parked_libs and runs new function pointer
        let v2 = loader.swap_dylib(2, &gen2_path).expect("load gen2");
        assert_eq!(loader.generation(), 2);
        assert_eq!(loader.parked_count(), 1);
        assert_eq!(v2.systems.len(), 1);
        assert_eq!(v2.systems[0].slug, "gen2_sys");
        (v2.systems[0].run)(&mut SystemCtx::new(&mut host));
        assert_eq!(host.symbols, vec!["gen1_executed", "gen2_executed"]);

        // Bad header dylib must fail before touching mycelium_logic_vtable and keep gen2 intact
        let err = loader.swap_dylib(3, &bad_header_path).unwrap_err();
        assert!(
            matches!(err, LoaderError::AbiMismatch(ref msg) if msg.contains("ABI version")),
            "expected AbiMismatch, got {err:?}"
        );
        assert_eq!(loader.generation(), 2);
        assert_eq!(loader.parked_count(), 1);
        assert_eq!(loader.active_vtable().systems[0].slug, "gen2_sys");

        // Missing symbols and missing files report structured errors without mutating state
        let sym_err = loader.swap_dylib(3, &missing_sym_path).unwrap_err();
        assert!(
            matches!(
                sym_err,
                LoaderError::SymbolNotFound {
                    symbol: SYMBOL_LOGIC_HEADER,
                    ..
                }
            ),
            "expected SymbolNotFound, got {sym_err:?}"
        );
        let open_err = loader
            .swap_dylib(3, &tmp.path().join(dylib_filename("does_not_exist")))
            .unwrap_err();
        assert!(matches!(open_err, LoaderError::LoadFailed { .. }));

        // Verify bounded retired library parking saturates at MAX_PARKED_LIBRARIES (4)
        for generation in 3_u64..=8 {
            let epoch_copy = tmp
                .path()
                .join(dylib_filename(&format!("game_logic_gen{generation}")));
            fs::copy(&gen2_path, &epoch_copy).expect("copy epoch dylib");
            let v = loader
                .swap_dylib(generation, &epoch_copy)
                .expect("swap epoch copy");
            assert_eq!(loader.generation(), generation);
            let expected_parked = ((generation - 1) as usize).min(MAX_PARKED_LIBRARIES);
            assert_eq!(loader.parked_count(), expected_parked);
            (v.systems[0].run)(&mut SystemCtx::new(&mut host));
        }
        assert_eq!(loader.parked_count(), MAX_PARKED_LIBRARIES);
        assert_eq!(host.symbols.len(), 8);

        drop(loader);

        // A worker can outlive both the retired-handle window and the host.
        let mut worker_host = MockWorldHost::default();
        (worker_logic.active_vtable().systems[0].run)(&mut SystemCtx::new(&mut worker_host));
        assert_eq!(worker_host.symbols, vec!["gen1_executed"]);
    }
}
