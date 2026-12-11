//! Desktop `Process` service adapter over `opencode_plugin_runtime::process::service`.

use std::rc::Rc;

use super::{Data, HostCtx, JsResult, JsVal, Val};
use crate::plugin_host::cx;
use crate::plugin_host::plugin::Half;
use crate::plugin_host::vm::Vmx;

/// Installs the desktop process resolver once so plugin child processes resolve bare `"opencode"`
/// through `servers::sidecar` (bundled/staged CLI + service env) and inherit the user's Unix
/// login-shell environment on GUI launches.
#[cfg(not(target_arch = "wasm32"))]
pub fn init_resolver() {
    opencode_plugin_runtime::process::set_resolver(resolve_program);
}

#[cfg(target_arch = "wasm32")]
pub fn init_resolver() {}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_program(program: &str) -> Option<opencode_plugin_runtime::process::Resolved> {
    if is_bare_opencode(program) {
        let (command, env) = crate::servers::sidecar::resolve_cli_command();
        let (resolved_program, prefix_args) = match command {
            Some(mut argv) if !argv.is_empty() => {
                let first = argv.remove(0);
                (first, argv)
            }
            _ => (program.to_owned(), Vec::new()),
        };
        return Some(opencode_plugin_runtime::process::Resolved {
            program: resolved_program,
            prefix_args,
            base_env: Some(env.into_iter().collect()),
        });
    }
    // `opencode-desktop`: this app's own binary, as `plugins/acp` starts the ACP bridge
    // (`opencode-desktop --acp-bridge`, `crates/acp-bridge`) — fork-only. The login shell's
    // environment comes along, so the bridge finds the agent (`devin`) where a terminal would.
    if program == "opencode-desktop"
        && let Some(exe) = std::env::current_exe().ok().and_then(|p| p.to_str().map(str::to_owned))
    {
        // The app's own data root (`RUNE_DIRS_ROOT`, a Drive run's or `--dirs-root`) goes with it, so
        // the bridge keeps its files in this app's data folder, not the login shell's default.
        let mut env = crate::servers::sidecar::login_env();
        // The process boundary: the one variable read from this process's environment to hand to
        // the child (`clippy.toml` bans ad-hoc `std::env::var` reads for app settings, not this).
        if let (Some(env), Some(root)) = (env.as_mut(), std::env::var_os("RUNE_DIRS_ROOT").and_then(|r| r.into_string().ok())) {
            env.insert("RUNE_DIRS_ROOT".to_owned(), root);
        }
        return Some(opencode_plugin_runtime::process::Resolved {
            program: exe,
            prefix_args: Vec::new(),
            base_env: env.map(|env| env.into_iter().collect()),
        });
    }
    let env = crate::servers::sidecar::login_env()?;
    Some(opencode_plugin_runtime::process::Resolved {
        program: program.to_owned(),
        prefix_args: Vec::new(),
        base_env: Some(env.into_iter().collect()),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn is_bare_opencode(program: &str) -> bool {
    #[cfg(windows)]
    {
        program.eq_ignore_ascii_case("opencode") || program.eq_ignore_ascii_case("opencode.exe")
    }
    #[cfg(not(windows))]
    {
        program == "opencode"
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    init_resolver();
    let v_vm = vmx.clone();
    opencode_plugin_runtime::process::service::build(
        ctx,
        obj,
        super::spec_half(vmx.half.kind),
        vmx.half.procs.clone(),
        move || v_vm.vm.get(),
        vmx.script_signal.clone(),
        || cx::with_app(|app| app.plugins.waker.clone()).flatten(),
    )
}

pub fn drain(half: &Half, vm: u64) -> Vec<(JsVal, Data)> {
    half.procs.drain(vm)
}

pub fn drain_bounded(half: &Half, vm: u64, limit: Option<usize>) -> (Vec<(JsVal, Data)>, bool) {
    half.procs.drain_bounded(vm, limit)
}

pub fn reap(half: &Half, keep_vm: Option<u64>) {
    half.procs.reap(keep_vm);
}
