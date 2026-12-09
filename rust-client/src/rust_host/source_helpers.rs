//! Local source helpers for scripts running inside this process's own Luau VM.
//!
//! This intentionally has no Roblox transport, process-memory, or account
//! access. Files live in a bounded in-memory workspace attached to one `Lua`.

use mlua::{Function, Lua, MultiValue, Table, Value, Variadic};
use serde_json::Value as Json;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

use super::world::WorldRef;

#[path = "source_crypto.rs"]
mod source_crypto;
#[path = "studio_schema.rs"]
mod studio_schema;

const MAX_SOURCE: usize = 100 * 1024 * 1024;
const MAX_FILE: usize = 100 * 1024 * 1024;
const MAX_TOTAL: usize = 256 * 1024 * 1024;
const MAX_ENTRIES: usize = 512;
const MAX_CLIPBOARD: usize = 128 * 1024;
const MAX_FFLAGS: usize = 512;
const MAX_FFLAG_NAME: usize = 256;
const MAX_FFLAG_VALUE: usize = 4096;
const MAX_MESSAGEBOX_TEXT: usize = 16 * 1024;
const MAX_MESSAGEBOX_CAPTION: usize = 1024;

#[derive(Clone)]
enum FFlagValue {
    Bool(bool),
    Int(i64),
    Number(f64),
    Str(String),
}

#[derive(Default)]
struct LocalState {
    files: HashMap<String, Vec<u8>>,
    folders: HashSet<String>,
    assets: HashMap<String, String>,
    console: Vec<(String, String)>,
    clipboard: Option<String>,
    fflags: HashMap<String, FFlagValue>,
    game_get_objects: Option<mlua::RegistryKey>,
    file_limit: usize,
    total_limit: usize,
    disk: Option<DiskMirror>,
}

/// UniversalSynSaveInstance and its two helper modules, bundled unmodified (see
/// vendor/universal-syn-save-instance/README.md for the licences and versions).
const SYNSAVEINSTANCE_SOURCE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../vendor/universal-syn-save-instance/saveinstance.luau"
));
const SYNSAVEINSTANCE_HELPERS: [(&str, &str); 2] = [
    (
        "StreamBuffer",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../vendor/universal-syn-save-instance/SomeHub-StreamBuffer.luau"
        )),
    ),
    (
        "UniversalMethodFinder",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../vendor/universal-syn-save-instance/SomeHub-UniversalMethodFinder.luau"
        )),
    ),
];

/// Returns a function that loads the bundled UniversalSynSaveInstance (once) and runs
/// it with its arguments. Its helpers are written to `ussi_cache/`, and while the script
/// loads, its requests for them (GitHub, then Codeberg) are answered with the bundled
/// copies, so loading needs no network.
/// The script's first save in a workspace also downloads the Roblox API dump (several
/// requests, a few MB) and probes this client (gethiddenproperty per value type, 64
/// yielded appends to test the file writer), several seconds in all. It keeps both
/// results in `ussi_cache/` and reads them back before doing that again, so they are
/// also kept in a cache shared by this machine's sessions (`ussi_cache_path`) and put
/// back into a new workspace: the dump per client version, the probe results per client
/// version and Rove build.
const SYNSAVEINSTANCE_LOADER: &str = r#"
local source_text, helper_texts, cache_read, cache_write = ...
local HELPER_BASES = {
    "https://raw.githubusercontent.com/luau/SomeHub/main/",
    "https://codeberg.org/phoriah/SomeHub/raw/branch/main/",
}
-- File in ussi_cache/ -> what the shared cache last held for it (false: nothing).
local CACHED = { API_DUMP = false, EXEC_STATE = false }
local loaded
local function seed_caches()
    for kind in CACHED do
        local path = "ussi_cache/" .. kind .. ".json"
        local has = pcall(function() assert(isfile(path)) end)
        local ok, text = pcall(cache_read, kind, version())
        if ok and type(text) == "string" then
            CACHED[kind] = text
            if not has then pcall(writefile, path, text) end
        end
    end
end
local function load()
    if loaded then return loaded end
    -- The bundled text is fetched from the host on first use, so it doesn't
    -- sit in every VM's heap.
    local source, helpers = source_text(), helper_texts()
    pcall(makefolder, "ussi_cache")
    local bundled = {}
    for name, text in helpers do
        local path = "ussi_cache/" .. name .. ".luau"
        local ok, cached = pcall(readfile, path)
        if not (ok and cached == text) then
            pcall(writefile, path, text)
        end
        for _, base in HELPER_BASES do
            bundled[base .. name .. ".luau"] = text
        end
    end
    seed_caches()
    local fn, err = loadstring(source, "saveinstance")
    if not fn then error("UniversalSynSaveInstance did not compile: " .. tostring(err), 2) end
    local original = __game_http_get
    local function serve_bundled(self, url, ...)
        if type(url) == "string" and bundled[url] and typeof(self) == "Instance" and self.ClassName == "DataModel" then
            return bundled[url]
        end
        return original(self, url, ...)
    end
    __game_http_get = serve_bundled
    local ok, result = pcall(fn)
    if __game_http_get == serve_bundled then __game_http_get = original end
    if not ok then error(result, 0) end
    loaded = result
    if type(loaded) ~= "function" then loaded = nil; error("UniversalSynSaveInstance did not load", 2) end
    return loaded
end
-- After a save, keep what the script downloaded or learned for the next session. Both
-- files are one JSON object keyed by version (the probe results by executor and version).
local function store_caches()
    local stored = true
    for kind, cached in CACHED do
        pcall(function()
            local text = readfile("ussi_cache/" .. kind .. ".json")
            if text == cached or string.sub(text, 1, 2) ~= '{"' or string.sub(text, -1) ~= "}"
                -- A probe still marked "crashed" is one that never reported back.
                or (kind == "EXEC_STATE" and string.find(text, '"crashed"', 1, true)) then
                stored = stored and text == cached
                return
            end
            if kind == "API_DUMP" and string.sub(text, 1, #version() + 4) ~= '{"' .. version() .. '":' then
                stored = false
                return
            end
            cache_write(kind, version(), text)
            CACHED[kind] = text
        end)
        stored = stored and CACHED[kind] ~= false
    end
    return stored
end
local watching
return function(...)
    local save = load()
    -- The caller may stop waiting (a timeout cancels its thread) before the first save
    -- finishes; keep what it has written by then from a thread of its own.
    if not watching and not store_caches() then
        watching = true
        task.spawn(function()
            for _ = 1, 120 do
                task.wait(1)
                if store_caches() then break end
            end
        end)
    end
    local results = table.pack(save(...))
    store_caches()
    return table.unpack(results, 1, results.n)
end
"#;

/// Where sessions on this machine keep UniversalSynSaveInstance's `kind` file (see
/// `SYNSAVEINSTANCE_LOADER`) for client `version`: under $XDG_CACHE_HOME/rove/ussi or
/// ~/.cache/rove/ussi. The probe results (`EXEC_STATE`) describe this client, so their
/// name also carries this build (the executable's size and modification time).
fn ussi_cache_path(kind: &str, version: &str) -> Option<PathBuf> {
    if version.is_empty()
        || version.len() > 64
        || !version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let name = match kind {
        "API_DUMP" => format!("API_DUMP-{version}.json"),
        "EXEC_STATE" => {
            let meta = std::env::current_exe().ok()?.metadata().ok()?;
            let modified = meta
                .modified()
                .ok()?
                .duration_since(SystemTime::UNIX_EPOCH)
                .ok()?
                .as_secs();
            format!("EXEC_STATE-{version}-{}-{modified}.json", meta.len())
        }
        _ => return None,
    };
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(base.join("rove").join("ussi").join(name))
}
const USSI_CACHE_LIMIT: u64 = 32 * 1024 * 1024;

/// A folder on disk backing the workspace (`ROVE_WORKSPACE_DIR`). Memory stays
/// the working copy; every change is written through, and reads pick up edits
/// made outside this client (another client, the web file browser) by
/// rescanning at most once a second, re-reading only files whose size or
/// modification time changed.
struct DiskMirror {
    root: PathBuf,
    scanned_at: Option<Instant>,
    stamps: HashMap<String, (u64, Option<SystemTime>)>,
}

fn stamp(meta: &std::fs::Metadata) -> (u64, Option<SystemTime>) {
    (meta.len(), meta.modified().ok())
}

impl DiskMirror {
    fn path(&self, rel: &str) -> PathBuf {
        let mut path = self.root.clone();
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            path.push(part);
        }
        path
    }
}

fn sync_disk(state: &mut LocalState) {
    let Some(disk) = state.disk.as_mut() else { return };
    if disk.scanned_at.is_some_and(|at| at.elapsed() < Duration::from_secs(1)) {
        return;
    }
    disk.scanned_at = Some(Instant::now());
    let mut folders = HashSet::from([String::new()]);
    let mut seen = HashMap::new();
    let mut stack = vec![(disk.root.clone(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if folders.len() + seen.len() >= MAX_ENTRIES {
                break;
            }
            let Ok(name) = entry.file_name().into_string() else { continue };
            if name.starts_with(".rove-tmp-") {
                continue;
            }
            // Never follow links out of the workspace.
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
            let child = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            if meta.is_dir() {
                folders.insert(child.clone());
                stack.push((entry.path(), child));
            } else if meta.is_file() {
                seen.insert(child, stamp(&meta));
            }
        }
    }
    let mut total = 0usize;
    let mut files = HashMap::with_capacity(seen.len());
    for (rel, st) in &seen {
        let bytes = match (disk.stamps.get(rel) == Some(st), state.files.remove(rel)) {
            (true, Some(bytes)) => bytes,
            _ => match std::fs::read(disk.path(rel)) {
                Ok(bytes) => bytes,
                Err(_) => continue,
            },
        };
        if bytes.len() > state.file_limit || total + bytes.len() > state.total_limit {
            continue;
        }
        total += bytes.len();
        files.insert(rel.clone(), bytes);
    }
    disk.stamps = seen;
    state.files = files;
    state.folders = folders;
}

fn disk_write(state: &mut LocalState, rel: &str) {
    let Some(disk) = state.disk.as_mut() else { return };
    let Some(bytes) = state.files.get(rel) else { return };
    let path = disk.path(rel);
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = dir.join(format!(".rove-tmp-{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
        if let Ok(meta) = std::fs::metadata(&path) {
            disk.stamps.insert(rel.to_owned(), stamp(&meta));
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn disk_remove(state: &mut LocalState, rel: &str, folder: bool) {
    let Some(disk) = state.disk.as_mut() else { return };
    let path = disk.path(rel);
    if folder {
        let _ = std::fs::remove_dir_all(&path);
        let prefix = format!("{rel}/");
        disk.stamps.retain(|p, _| !p.starts_with(&prefix));
    } else {
        let _ = std::fs::remove_file(&path);
        disk.stamps.remove(rel);
    }
}

fn disk_mkdir(state: &LocalState, rel: &str) {
    if let Some(disk) = state.disk.as_ref() {
        let _ = std::fs::create_dir_all(disk.path(rel));
    }
}

fn workspace_dir_from_env() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("ROVE_WORKSPACE_DIR")?);
    std::fs::create_dir_all(&dir).ok()?;
    Path::new(&dir).canonicalize().ok()
}

fn err(message: impl Into<String>) -> mlua::Error {
    mlua::Error::RuntimeError(message.into())
}

/// Drains captured print/warn records for an optional local UI adapter.
pub fn drain_console(lua: &Lua) -> Vec<(String, String)> {
    lua.app_data_mut::<Rc<RefCell<LocalState>>>()
        .map(|state| std::mem::take(&mut state.borrow_mut().console))
        .unwrap_or_default()
}

/// Record a bounded host diagnostic without invoking script-replaceable
/// `warn` or firing `LogService.MessageOut` from an inbound transport path.
pub(crate) fn record_host_warning(lua: &Lua, text: &str) -> bool {
    let Some(state) = lua
        .app_data_ref::<Rc<RefCell<LocalState>>>()
        .map(|state| state.clone())
    else {
        return false;
    };
    let Ok(mut state) = state.try_borrow_mut() else {
        return false;
    };
    if state.console.len() >= 4096 {
        return false;
    }
    let bounded = text.chars().take(512).collect();
    state.console.push(("warn".to_owned(), bounded));
    true
}

/// Emit an engine-authored warning the way `warn` does: one console line
/// plus `LogService.MessageOut` with `MessageWarning`. It never calls the
/// script-replaceable `warn` global, and a full console drops the line
/// instead of failing the frame that produced it.
pub(crate) fn engine_warning(lua: &Lua, world: &WorldRef, text: &str) -> mlua::Result<()> {
    let Some(state) = lua
        .app_data_ref::<Rc<RefCell<LocalState>>>()
        .map(|state| state.clone())
    else {
        return Ok(());
    };
    {
        let Ok(mut state) = state.try_borrow_mut() else {
            return Ok(());
        };
        if state.console.len() >= 4096 {
            return Ok(());
        }
        state.console.push(("warn".to_owned(), text.to_owned()));
    }
    message_out(lua, world, text.as_bytes(), true)
}

/// Emit an engine-authored LogService message of any `MessageType` (Roblox
/// logs some engine failures as `MessageError` lines that scripts can see in
/// `MessageOut` and `GetLogHistory`). Like `engine_warning`, it never calls a
/// script-replaceable global and drops the line when the console is full.
pub(crate) fn engine_log(lua: &Lua, world: &WorldRef, text: &[u8], message_type: &'static str) -> mlua::Result<()> {
    let Some(state) = lua
        .app_data_ref::<Rc<RefCell<LocalState>>>()
        .map(|state| state.clone())
    else {
        return Ok(());
    };
    {
        let Ok(mut state) = state.try_borrow_mut() else {
            return Ok(());
        };
        if state.console.len() >= 4096 {
            return Ok(());
        }
        let kind = if message_type == "MessageWarning" { "warn" } else { "info" };
        state.console.push((kind.to_owned(), String::from_utf8_lossy(text).into_owned()));
    }
    message_out_typed(lua, world, text, message_type)
}

/// Returns the VM-local clipboard value; it never reads the OS clipboard.
pub fn clipboard_text(lua: &Lua) -> Option<String> {
    lua.app_data_ref::<Rc<RefCell<LocalState>>>()
        .and_then(|state| state.borrow().clipboard.clone())
}

// Notify listeners when output is produced, not when the UI drains it. Signal
// callbacks use the scheduler, so a listener can log without a RefCell reentry.
/// The running thread's Lua frames, innermost first, as Roblox lists them
/// under "Stack Begin": (source, line, function name). Native frames and
/// mlua's own member helpers are left out.
pub(crate) fn current_frames(lua: &Lua) -> Vec<(String, i64, String)> {
    let state = lua.current_state_ptr();
    let mut frames = Vec::new();
    let text = |ptr: *const std::os::raw::c_char| {
        if ptr.is_null() {
            String::new()
        } else {
            unsafe { std::ffi::CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
        }
    };
    for level in 0..64 {
        let mut ar: mlua::ffi::lua_Debug = unsafe { std::mem::zeroed() };
        if unsafe { mlua::ffi::lua_getinfo(state, level, c"sln".as_ptr(), &mut ar) } == 0 {
            break;
        }
        if text(ar.what) == "C" {
            continue;
        }
        let source = text(ar.short_src);
        // mlua's member helpers and Rove's own glue chunks ("=[C]") are no
        // frames a Roblox script sees.
        if source.starts_with("__mlua_") || source == "[C]" {
            continue;
        }
        frames.push((source, ar.currentline as i64, text(ar.name)));
    }
    frames
}

/// The " Stack Begin ... Stack End" block Roblox appends to logged errors
/// and warnings.
fn stack_block(frames: &[(String, i64, String)]) -> String {
    let mut text = String::from("\n    Stack Begin");
    for (source, line, name) in frames {
        text.push_str(&format!("\n    Script '{source}', Line {line}"));
        if !name.is_empty() {
            text.push_str(&format!(" - function {name}"));
        }
    }
    text.push_str("\n    Stack End");
    text
}

/// An engine warning with the calling script's stack, as Roblox logs a
/// coerced argument ("argument #1 expects a string, but table was passed").
pub(crate) fn engine_warning_with_stack(lua: &Lua, text: &str) -> mlua::Result<()> {
    let Some(world) = lua.app_data_ref::<WorldRef>().map(|world| world.clone()) else {
        return Ok(());
    };
    let text = format!("{text}{}", stack_block(&current_frames(lua)));
    engine_warning(lua, &world, &text)
}

/// An engine error logged (not raised) with the calling script's stack, as
/// Roblox logs "Maximum re-entrancy depth (80) exceeded calling task.defer":
/// one `MessageError` line, no ScriptContext.Error (checked on a server).
pub(crate) fn engine_error_with_stack(lua: &Lua, text: &str) -> mlua::Result<()> {
    let Some(world) = lua.app_data_ref::<WorldRef>().map(|world| world.clone()) else {
        return Ok(());
    };
    let text = format!("{text}{}", stack_block(&current_frames(lua)));
    message_out_typed(lua, &world, text.as_bytes(), "MessageError")
}

/// A game script's uncaught error, logged the way a Roblox server does
/// (checked with task.spawn/defer/delay, event handlers and coroutines):
/// LogService gets one `MessageError` line
/// ("msg\n    Stack Begin\n    Script 'X', Line 5 - function f\n    Stack End"),
/// queued in order with the prints around it.
pub(crate) fn log_script_error(lua: &Lua, error: &super::scheduler::ScriptError) -> mlua::Result<()> {
    let Some(world) = lua.app_data_ref::<WorldRef>().map(|world| world.clone()) else {
        return Ok(());
    };
    let mut text = error.message.clone();
    text.extend_from_slice(stack_block(&error.frames).as_bytes());
    message_out_typed(lua, &world, &text, "MessageError")
}

/// `ScriptContext.Error` for a game script's uncaught error: (msg,
/// "X, line 5 - function f\n", script). A thread that died in a native
/// function alone (task.spawn(error, "x")) has no frames and no script.
pub(crate) fn report_script_error(
    lua: &Lua,
    error: &super::scheduler::ScriptError,
    script: Value,
) -> mlua::Result<()> {
    let Some(world) = lua.app_data_ref::<WorldRef>().map(|world| world.clone()) else {
        return Ok(());
    };
    let mut trace = String::new();
    for (source, line, name) in &error.frames {
        let function = if name.is_empty() { String::new() } else { format!(" - function {name}") };
        trace.push_str(&format!("{source}, line {line}{function}\n"));
    }
    let ids = {
        let world = world.borrow();
        let mut ids = world.nodes.class_ids("ScriptContext");
        ids.retain(|id| world.nodes.is_live(id));
        ids
    };
    let script = if error.frames.is_empty() { Value::Nil } else { script };
    let args = MultiValue::from_vec(vec![
        Value::String(lua.create_string(&error.message)?),
        Value::String(lua.create_string(&trace)?),
        script,
    ]);
    for id in ids {
        super::signals::fire(lua, &world, &id, "Error", args.clone())?;
    }
    Ok(())
}

fn message_out(lua: &Lua, world: &WorldRef, text: &[u8], warning: bool) -> mlua::Result<()> {
    message_out_typed(lua, world, text, if warning { "MessageWarning" } else { "MessageOutput" })
}

fn message_out_typed(lua: &Lua, world: &WorldRef, text: &[u8], message_type: &'static str) -> mlua::Result<()> {
    let ids = {
        let world = world.borrow();
        let mut ids = world.nodes.class_ids("LogService");
        ids.retain(|id| world.nodes.is_live(id));
        ids
    };
    for id in ids {
        if !queue_message_out(lua, world, &id, text, message_type) {
            fire_message_out(lua, world, &id, text, message_type)?;
        }
    }
    Ok(())
}

/// The most LogService messages that wait for delivery at once; Roblox
/// delivers once per resumption cycle, so this only bounds a runaway loop.
const MAX_PENDING_LOG: usize = 4096;

struct PendingLogMessage {
    world: std::rc::Weak<RefCell<super::world::World>>,
    log_id: String,
    text: Vec<u8>,
    message_type: &'static str,
}

/// LogService messages logged since the last delivery.
#[derive(Default)]
pub(crate) struct PendingLog {
    messages: Vec<PendingLogMessage>,
    delivering: bool,
}

pub(crate) type PendingLogRef = Rc<RefCell<PendingLog>>;

/// Roblox (checked) delivers LogService messages once the scheduler's queue
/// has run dry, after every deferred thread and WaitForChild resume: a
/// MessageOut connection made later in the same cycle still gets messages
/// logged before it, `GetLogHistory` gains them only then, and a message
/// logged while they are delivered (print/warn in a MessageOut handler) is
/// dropped. Returns false when there is no scheduler to deliver it later;
/// the caller delivers it now.
pub(crate) fn queue_message_out(
    lua: &Lua,
    world: &WorldRef,
    log_id: &str,
    text: &[u8],
    message_type: &'static str,
) -> bool {
    if lua.app_data_ref::<super::scheduler::SchedulerRef>().is_none()
        || lua.app_data_ref::<super::signals::SignalHubRef>().is_none()
    {
        return false;
    }
    let pending = match lua.app_data_ref::<PendingLogRef>().map(|pending| pending.clone()) {
        Some(pending) => pending,
        None => {
            let pending = PendingLogRef::default();
            lua.set_app_data(pending.clone());
            pending
        }
    };
    let Ok(mut pending) = pending.try_borrow_mut() else {
        return true;
    };
    if pending.delivering || pending.messages.len() >= MAX_PENDING_LOG {
        return true;
    }
    pending.messages.push(PendingLogMessage {
        world: Rc::downgrade(world),
        log_id: log_id.to_owned(),
        text: text.to_vec(),
        message_type,
    });
    true
}

/// Whether LogService messages wait for delivery.
pub(crate) fn has_pending_messages(lua: &Lua) -> bool {
    lua.app_data_ref::<PendingLogRef>()
        .is_some_and(|pending| pending.try_borrow().is_ok_and(|pending| !pending.messages.is_empty()))
}

/// Deliver the waiting LogService messages (MessageOut, and through Rove's
/// own listener, GetLogHistory) in the order they were logged.
pub(crate) fn deliver_pending_messages(lua: &Lua) -> mlua::Result<()> {
    let Some(pending) = lua.app_data_ref::<PendingLogRef>().map(|pending| pending.clone()) else {
        return Ok(());
    };
    let messages = {
        let Ok(mut state) = pending.try_borrow_mut() else {
            return Ok(());
        };
        if state.delivering || state.messages.is_empty() {
            return Ok(());
        }
        state.delivering = true;
        std::mem::take(&mut state.messages)
    };
    let mut result = Ok(());
    let fire_all = || -> mlua::Result<()> {
        for message in messages {
            let Some(world) = message.world.upgrade() else { continue };
            if !world.borrow().nodes.is_live(&message.log_id) {
                continue;
            }
            fire_message_out(lua, &world, &message.log_id, &message.text, message.message_type)?;
        }
        Ok(())
    };
    // The handlers run now, up to their first yield, while delivery is on:
    // what they log is dropped, what they defer runs later as usual.
    match lua.app_data_ref::<super::scheduler::SchedulerRef>().map(|scheduler| scheduler.clone()) {
        Some(scheduler) => match super::scheduler::frame_callback_batch(&scheduler, fire_all) {
            Ok(handlers) => {
                for (thread, _) in handlers {
                    super::scheduler::run_now(lua, &thread);
                }
            }
            Err(error) => result = Err(error),
        },
        None => result = fire_all(),
    }
    pending.borrow_mut().delivering = false;
    result
}

fn fire_message_out(lua: &Lua, world: &WorldRef, id: &str, text: &[u8], message_type: &'static str) -> mlua::Result<()> {
    let kind = super::enums::enum_item(lua, "MessageType", message_type)?;
    let args = MultiValue::from_vec(vec![Value::String(lua.create_string(text)?), Value::UserData(kind), Value::Nil]);
    super::signals::fire(lua, world, id, "MessageOut", args)
}

fn norm_path(input: &str) -> mlua::Result<String> {
    if input.len() > 1024 || input.contains('\0') || input.starts_with('/') || input.contains(':') {
        return Err(err("path must be relative to the VM workspace"));
    }
    let normalized = input.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.pop().is_none() => return Err(err("path escapes the VM workspace")),
            ".." => {}
            _ => parts.push(part),
        }
    }
    Ok(parts.join("/"))
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

fn workspace_uri(path: &str) -> String {
    let mut uri = String::from("rbxasset://workspace/");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            uri.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut uri, "%{byte:02X}");
        }
    }
    uri
}

fn decode_workspace_uri(uri: &str) -> Option<String> {
    let encoded = uri.strip_prefix("rbxasset://workspace/")?;
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = (*bytes.get(i + 1)? as char).to_digit(16)? as u8;
            let lo = (*bytes.get(i + 2)? as char).to_digit(16)? as u8;
            decoded.push((hi << 4) | lo);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(decoded).ok()?;
    norm_path(&path).ok()
}

/// Resolves an asset URI only from this VM's in-memory workspace.
pub fn resolve_workspace_asset(lua: &Lua, uri: &str) -> Option<Vec<u8>> {
    lua.app_data_ref::<Rc<RefCell<LocalState>>>()
        .and_then(|state| {
            let state = state.borrow();
            let path = state.assets.get(uri)?;
            if decode_workspace_uri(uri).as_deref() != Some(path.as_str()) {
                return None;
            }
            state.files.get(path).cloned()
        })
}

fn insert_dirs(state: &mut LocalState, path: &str) -> mlua::Result<()> {
    let mut prefix = String::new();
    let mut pending = Vec::new();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        if state.files.contains_key(&prefix) {
            return Err(err("path is a file"));
        }
        if !state.folders.contains(&prefix) {
            pending.push(prefix.clone());
        }
    }
    if state.files.len() + state.folders.len() + pending.len() > MAX_ENTRIES {
        return Err(err("workspace entry limit exceeded"));
    }
    for folder in &pending {
        disk_mkdir(state, folder);
    }
    state.folders.extend(pending);
    Ok(())
}

fn is_disallowed_extension(ext: &str) -> bool {
    matches!(
        ext,
        "exe"
            | "com"
            | "scr"
            | "pif"
            | "cpl"
            | "msc"
            | "bat"
            | "cmd"
            | "ps1"
            | "psd1"
            | "vbs"
            | "vbe"
            | "js"
            | "jse"
            | "wsf"
            | "wsh"
            | "hta"
            | "scf"
            | "lnk"
            | "zip"
            | "rar"
            | "7z"
            | "cab"
            | "iso"
            | "img"
            | "xml"
            | "msi"
            | "msp"
            | "reg"
            | "inf"
            | "url"
    )
}

fn store_workspace_file(state: &mut LocalState, raw_path: &str, data: Vec<u8>) -> mlua::Result<String> {
    sync_disk(state);
    let path = norm_path(raw_path)?;
    if path.is_empty() {
        return Err(err("file path is empty"));
    }
    if data.len() > state.file_limit {
        return Err(err("file exceeds configured byte quota"));
    }
    if state.folders.contains(&path) {
        return Err(err("path is a folder"));
    }
    let total: usize = state.files.values().map(Vec::len).sum();
    let next = total - state.files.get(&path).map_or(0, Vec::len) + data.len();
    if next > state.total_limit {
        return Err(err("workspace exceeds configured byte quota"));
    }
    if let Some(extension) = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()) {
        if is_disallowed_extension(extension.as_str()) {
            return Err(err("file extension is not allowed"));
        }
    }
    let parent_path = parent(&path).to_owned();
    let mut prefix = String::new();
    let mut dirs_needed = 0usize;
    for part in parent_path.split('/').filter(|p| !p.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        if !state.folders.contains(&prefix) {
            dirs_needed += 1;
        }
    }
    if state.files.len()
        + state.folders.len()
        + dirs_needed
        + usize::from(!state.files.contains_key(&path))
        > MAX_ENTRIES
    {
        return Err(err("workspace entry limit exceeded"));
    }
    insert_dirs(state, &parent_path)?;
    state.files.insert(path.clone(), data);
    if state.files.len() + state.folders.len() > MAX_ENTRIES {
        return Err(err("workspace entry limit exceeded"));
    }
    disk_write(state, &path);
    Ok(path)
}

/// Adds to the end of a file, creating it when it does not exist. The quotas are the same
/// as for writing the whole file; only the new bytes are copied and written, so a file
/// written in many pieces costs its size once, not once per piece.
fn append_workspace_file(state: &mut LocalState, raw_path: &str, data: &[u8]) -> mlua::Result<()> {
    sync_disk(state);
    let path = norm_path(raw_path)?;
    let Some(existing) = state.files.get(&path).map(Vec::len) else {
        return store_workspace_file(state, raw_path, data.to_vec()).map(|_| ());
    };
    if existing + data.len() > state.file_limit {
        return Err(err("file exceeds configured byte quota"));
    }
    let total: usize = state.files.values().map(Vec::len).sum();
    if total + data.len() > state.total_limit {
        return Err(err("workspace exceeds configured byte quota"));
    }
    if let Some(file) = state.files.get_mut(&path) {
        file.extend_from_slice(data);
    }
    disk_append(state, &path, existing, data);
    Ok(())
}

/// Writes the bytes just added to a file through to disk. The file on disk is appended to
/// only while it is exactly what memory held before; otherwise it is written again whole.
fn disk_append(state: &mut LocalState, rel: &str, previous_len: usize, data: &[u8]) {
    let Some(disk) = state.disk.as_mut() else { return };
    let path = disk.path(rel);
    let in_step = std::fs::metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() == previous_len as u64);
    let appended = in_step
        && std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, data))
            .is_ok();
    if !appended {
        return disk_write(state, rel);
    }
    if let Ok(meta) = std::fs::metadata(&path) {
        disk.stamps.insert(rel.to_owned(), stamp(&meta));
    }
}

fn normalize_fflag_key(raw: &str) -> mlua::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_FFLAG_NAME || trimmed.contains('\0') {
        return Err(err("FFlag name must be 1..=256 non-NUL bytes"));
    }
    const PREFIXES: &[&str] = &[
        "DFFlag", "DFString", "DFInt", "DFLog", "SFFlag", "SFString", "SFInt", "FFlag", "FString",
        "FInt", "FLog",
    ];
    for prefix in PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if !rest.is_empty() {
                return Ok(rest.to_owned());
            }
        }
    }
    Ok(trimmed.to_owned())
}

fn read_workspace_model_bytes(lua: &Lua, state: &Rc<RefCell<LocalState>>, uri: &str) -> mlua::Result<Vec<u8>> {
    if let Some(bytes) = resolve_workspace_asset(lua, uri) {
        return Ok(bytes);
    }
    if uri.starts_with("rbxasset://workspace/") {
        let path = decode_workspace_uri(uri)
            .ok_or_else(|| err("invalid workspace asset URI"))?;
        return state
            .borrow()
            .files
            .get(&path)
            .cloned()
            .ok_or_else(|| err("workspace asset file does not exist"));
    }
    if uri.contains("://") {
        return Err(err("GetObjects supports VM workspace assets and relative workspace paths"));
    }
    let path = norm_path(uri)?;
    if path.is_empty() {
        return Err(err("GetObjects asset path is empty"));
    }
    state
        .borrow()
        .files
        .get(&path)
        .cloned()
        .ok_or_else(|| err("workspace model file does not exist"))
}

fn game_get_objects_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    if key != "GetObjects" || !super::world::is_a(ctx, id, "DataModel") {
        return Ok(None);
    }
    let Some(state) = lua
        .app_data_ref::<Rc<RefCell<LocalState>>>()
        .map(|s| s.clone())
    else {
        return Ok(None);
    };
    let state_borrow = state.borrow();
    let Some(reg_key) = state_borrow.game_get_objects.as_ref() else {
        return Ok(None);
    };
    let func: Value = lua.registry_value(reg_key)?;
    Ok(Some(func))
}

mod rbx_xml {
    use super::studio_schema::{self, Kind, SharedStrings, StudioSchema};
    use super::{err, Json};
    use crate::rust_host::world::{self, World, WorldRef};
    use mlua::{AnyUserData, Lua, ObjectLike, Table, Value};
    use serde_json::{json, Map as JsonMap};
    use std::collections::{BTreeSet, HashMap, HashSet};

    pub(super) const MAX_XML_NODES: usize = 50_000;
    /// The largest file saved or loaded. The workspace takes files up to 100 MiB.
    pub(super) const MAX_XML_BYTES: usize = 96 * 1024 * 1024;
    const TOO_BIG: &str = "saveinstance XML output exceeds 96 MiB limit";
    thread_local! {
        // Tests lower the limit, to exercise the fallback without building 96 MiB of XML.
        static XML_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_XML_BYTES) };
    }
    fn xml_limit() -> usize {
        XML_LIMIT.with(std::cell::Cell::get)
    }
    #[cfg(test)]
    pub(super) fn set_xml_limit(bytes: usize) {
        XML_LIMIT.with(|limit| limit.set(bytes));
    }
    const MAX_XML_DEPTH: usize = 256;
    const IDENTITY_ROT: [f64; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

    pub(super) struct SaveOptions {
        pub file_path: String,
        pub decompile: bool,
        pub remove_player_characters: bool,
        pub nil_instances: bool,
        pub return_string: bool,
        /// Write SharedString data (mesh, union and collision data). Off with
        /// `IgnoreSharedStrings = true`, for a smaller file.
        pub shared_strings: bool,
    }

    fn find_datamodel_id(world: &World) -> mlua::Result<String> {
        if let Some(id) = world.nodes.first_live_id_of_class("DataModel") {
            return Ok(id);
        }
        if world.nodes.is_live("game") && world.nodes.class_name("game") == Some("DataModel") {
            return Ok("game".to_owned());
        }
        Err(err("DataModel is unavailable in this world"))
    }

    fn opt_bool_field(table: &Table, key: &str) -> mlua::Result<Option<bool>> {
        match table.get::<Value>(key)? {
            Value::Nil => Ok(None),
            Value::Boolean(flag) => Ok(Some(flag)),
            _ => Err(err(format!("saveinstance option '{key}' must be a boolean"))),
        }
    }

    fn opt_string_field(table: &Table, key: &str) -> mlua::Result<Option<String>> {
        match table.get::<Value>(key)? {
            Value::Nil => Ok(None),
            Value::String(s) => Ok(Some(s.to_str()?.to_owned())),
            _ => Err(err(format!("saveinstance option '{key}' must be a string"))),
        }
    }

    pub(super) fn parse_save_call(
        ctx: &WorldRef,
        arg1: Option<Value>,
        arg2: Option<Value>,
    ) -> mlua::Result<(String, SaveOptions)> {
        let (target_id, opts_table) = match arg1 {
            None | Some(Value::Nil) => {
                let dm = find_datamodel_id(&ctx.borrow())?;
                let opts = match arg2 {
                    None | Some(Value::Nil) => None,
                    Some(Value::Table(t)) => Some(t),
                    Some(_) => return Err(err("saveinstance options must be a table")),
                };
                (dm, opts)
            }
            Some(Value::Table(t)) => {
                if !matches!(arg2, None | Some(Value::Nil)) {
                    return Err(err("saveinstance accepts at most one options table"));
                }
                let explicit_obj = match t.get::<Value>("Object")? {
                    Value::Nil => t.get::<Value>("Instance")?,
                    other => other,
                };
                let target = match explicit_obj {
                    Value::Nil => find_datamodel_id(&ctx.borrow())?,
                    val @ Value::UserData(_) => checked_live_instance(ctx, &val)?,
                    _ => return Err(err("saveinstance Object option must be an Instance")),
                };
                (target, Some(t))
            }
            Some(val @ Value::UserData(_)) => {
                let target = checked_live_instance(ctx, &val)?;
                let opts = match arg2 {
                    None | Some(Value::Nil) => None,
                    Some(Value::Table(t)) => Some(t),
                    Some(_) => return Err(err("saveinstance options must be a table")),
                };
                (target, opts)
            }
            Some(_) => {
                return Err(err(
                    "saveinstance expects an optional Instance and/or options table",
                ))
            }
        };

        let is_datamodel = world::is_a(ctx, &target_id, "DataModel");
        let default_path = if is_datamodel {
            "place.rbxlx".to_owned()
        } else {
            "instance.rbxmx".to_owned()
        };

        let mut file_path = None;
        let mut decompile = false;
        let mut remove_player_characters = false;
        let mut nil_instances = false;
        let mut return_string = false;
        let mut shared_strings = true;

        if let Some(table) = opts_table {
            for key in ["FilePath", "FileName", "file_path"] {
                if let Some(val) = opt_string_field(&table, key)? {
                    if file_path.is_none() {
                        file_path = Some(val);
                    }
                }
            }
            if let Some(flag) = opt_bool_field(&table, "Decompile")? {
                decompile = flag;
            }
            if let Some(flag) = opt_bool_field(&table, "RemovePlayerCharacters")? {
                remove_player_characters = flag;
            }
            if let Some(flag) = opt_bool_field(&table, "NilInstances")? {
                nil_instances = flag;
            }
            if let Some(flag) = opt_bool_field(&table, "ReturnString")? {
                return_string = flag;
            }
            if let Some(flag) = opt_bool_field(&table, "IgnoreSharedStrings")? {
                shared_strings = !flag;
            }
        }

        Ok((
            target_id,
            SaveOptions {
                file_path: file_path.unwrap_or(default_path),
                decompile,
                remove_player_characters,
                nil_instances,
                return_string,
                shared_strings,
            },
        ))
    }

    fn checked_live_instance(ctx: &WorldRef, value: &Value) -> mlua::Result<String> {
        if !world::instance_belongs_to(value, ctx) {
            return Err(err("saveinstance expects an Instance from this world"));
        }
        let id = world::instance_id(value)
            .ok_or_else(|| err("saveinstance expects an Instance"))?;
        if !ctx.borrow().nodes.is_live(&id) {
            return Err(err("saveinstance expects a live Instance"));
        }
        Ok(id)
    }

    fn class_has_ancestor(class: &str, expected: &str) -> bool {
        class == expected || world::class_chain(class).iter().any(|c| c == expected)
    }

    fn is_script_class(class: &str) -> bool {
        matches!(class, "Script" | "LocalScript" | "ModuleScript")
            || class_has_ancestor(class, "LuaSourceContainer")
    }

    struct SerialNode {
        id: Option<String>,
        class_name: String,
        name: String,
        referent: String,
        children: Vec<SerialNode>,
    }

    fn collect_player_character_ids(world: &World) -> HashSet<String> {
        let mut chars = HashSet::new();
        for player_id in world.nodes.class_ids("Player") {
            if !world.nodes.is_live(&player_id) {
                continue;
            }
            if let Ok(prop) = world::get_property_from_world(world, &player_id, "Character") {
                if let Some(cid) = prop.get("$ref").and_then(Json::as_str) {
                    if !cid.is_empty() {
                        chars.insert(cid.to_owned());
                    }
                }
            }
        }
        chars
    }

    fn build_serial_tree(
        world: &World,
        target_id: &str,
        opts: &SaveOptions,
    ) -> mlua::Result<(Vec<SerialNode>, HashMap<String, String>)> {
        let skipped_chars = if opts.remove_player_characters {
            collect_player_character_ids(world)
        } else {
            HashSet::new()
        };
        let mut visited = HashSet::new();
        let mut referent_map = HashMap::new();
        let mut counter = 0usize;

        fn build_one(
            world: &World,
            id: &str,
            depth: usize,
            skipped_chars: &HashSet<String>,
            visited: &mut HashSet<String>,
            referent_map: &mut HashMap<String, String>,
            counter: &mut usize,
        ) -> mlua::Result<Option<SerialNode>> {
            if depth > MAX_XML_DEPTH {
                return Err(err("saveinstance hierarchy depth limit exceeded"));
            }
            if skipped_chars.contains(id) || !world.nodes.is_live(id) {
                return Ok(None);
            }
            if !visited.insert(id.to_owned()) {
                return Ok(None);
            }
            if visited.len() > MAX_XML_NODES {
                return Err(err("saveinstance node limit exceeded (50000)"));
            }
            let Some(class_name) = world.nodes.class_name(id).map(ToOwned::to_owned) else {
                return Ok(None);
            };
            let name = world
                .nodes
                .header_name(id)
                .map(|c| c.into_owned())
                .unwrap_or_else(|| class_name.clone());
            *counter += 1;
            let referent = format!("RBX{:016X}", *counter);
            referent_map.insert(id.to_owned(), referent.clone());

            let child_ids = world.live_children(id);
            let mut children = Vec::with_capacity(child_ids.len());
            for child_id in child_ids {
                if let Some(child_node) = build_one(
                    world,
                    &child_id,
                    depth + 1,
                    skipped_chars,
                    visited,
                    referent_map,
                    counter,
                )? {
                    children.push(child_node);
                }
            }
            Ok(Some(SerialNode {
                id: Some(id.to_owned()),
                class_name,
                name,
                referent,
                children,
            }))
        }

        let is_datamodel = world.nodes.class_name(target_id) == Some("DataModel");
        let mut roots = Vec::new();
        if is_datamodel {
            visited.insert(target_id.to_owned());
            for child_id in world.live_children(target_id) {
                if let Some(node) = build_one(
                    world,
                    &child_id,
                    0,
                    &skipped_chars,
                    &mut visited,
                    &mut referent_map,
                    &mut counter,
                )? {
                    roots.push(node);
                }
            }
        } else if let Some(node) = build_one(
            world,
            target_id,
            0,
            &skipped_chars,
            &mut visited,
            &mut referent_map,
            &mut counter,
        )? {
            roots.push(node);
        }

        if opts.nil_instances {
            let service_ids: HashSet<&str> = world.services.values().map(String::as_str).collect();
            let mut nil_ids = Vec::new();
            for id in world.header_order() {
                if visited.contains(id) || id.starts_with("local:engine:") || service_ids.contains(id) {
                    continue;
                }
                if !world.nodes.is_live(id) {
                    continue;
                }
                if world.nodes.parent_str(id).flatten().is_some() {
                    continue;
                }
                if world.nodes.class_name(id) == Some("DataModel") {
                    continue;
                }
                nil_ids.push(id.to_owned());
            }
            if !nil_ids.is_empty() {
                counter += 1;
                let folder_ref = format!("RBX{:016X}", counter);
                let mut nil_children = Vec::with_capacity(nil_ids.len());
                for nil_id in nil_ids {
                    if let Some(child) = build_one(
                        world,
                        &nil_id,
                        1,
                        &skipped_chars,
                        &mut visited,
                        &mut referent_map,
                        &mut counter,
                    )? {
                        nil_children.push(child);
                    }
                }
                if !nil_children.is_empty() {
                    roots.push(SerialNode {
                        id: None,
                        class_name: "Folder".to_owned(),
                        name: "Nil Instances".to_owned(),
                        referent: folder_ref,
                        children: nil_children,
                    });
                }
            }
        }

        Ok((roots, referent_map))
    }

    pub(super) fn collect_scripts_needing_decompile(
        lua: &Lua,
        ctx: &WorldRef,
        arg1: Option<Value>,
        arg2: Option<Value>,
    ) -> mlua::Result<Value> {
        let (target_id, opts) = parse_save_call(ctx, arg1, arg2)?;
        if !opts.decompile {
            return Ok(Value::Nil);
        }
        let script_ids = {
            let world = ctx.borrow();
            let (roots, _) = build_serial_tree(&world, &target_id, &opts)?;
            let mut out = Vec::new();
            fn walk_scripts(world: &World, nodes: &[SerialNode], out: &mut Vec<String>) {
                for node in nodes {
                    if let Some(id) = &node.id {
                        if is_script_class(&node.class_name) {
                            let has_readable_text = match world::get_property_from_world(world, id, "Source") {
                                Ok(Json::String(s)) => {
                                    !s.is_empty()
                                        && !crate::rust_host::lifecycle::looks_like_bytecode(s.as_bytes())
                                }
                                _ => false,
                            };
                            if !has_readable_text {
                                out.push(id.clone());
                            }
                        }
                    }
                    walk_scripts(world, &node.children, out);
                }
            }
            walk_scripts(&world, &roots, &mut out);
            out
        };
        if script_ids.is_empty() {
            return Ok(Value::Nil);
        }
        let list = lua.create_table_with_capacity(script_ids.len(), 0)?;
        for (idx, id) in script_ids.into_iter().enumerate() {
            let entry = lua.create_table_with_capacity(0, 2)?;
            entry.raw_set("id", id.as_str())?;
            entry.raw_set("instance", world::instance(lua, ctx, &id)?)?;
            list.raw_set(idx + 1, entry)?;
        }
        Ok(Value::Table(list))
    }

    fn well_known_serializable_properties(ancestor: &str) -> &'static [&'static str] {
        match ancestor {
            "Instance" => &["Archivable"],
            "Model" => &["PrimaryPart", "WorldPivot", "LevelOfDetail", "ModelStreamingMode"],
            "BasePart" => &[
                "Anchored",
                "CanCollide",
                "CanTouch",
                "CanQuery",
                "Massless",
                "RootPriority",
                "Size",
                "CFrame",
                "Color",
                "Transparency",
                "Reflectance",
                "Material",
                "CastShadow",
                "Locked",
                "AssemblyLinearVelocity",
                "AssemblyAngularVelocity",
            ],
            "Part" => &["Shape"],
            "MeshPart" => &["MeshId", "TextureID", "DoubleSided"],
            "Attachment" => &["CFrame", "Visible"],
            "JointInstance" => &["Part0", "Part1", "C0", "C1", "Enabled"],
            "WeldConstraint" | "NoCollisionConstraint" => &["Part0", "Part1", "Enabled"],
            "Constraint" => &["Attachment0", "Attachment1", "Enabled", "Visible"],
            "AlignPosition" => &[
                "MaxForce",
                "MaxVelocity",
                "Responsiveness",
                "RigidityEnabled",
                "ReactionForceEnabled",
                "Mode",
            ],
            "AlignOrientation" => &[
                "MaxTorque",
                "MaxAngularVelocity",
                "Responsiveness",
                "RigidityEnabled",
                "ReactionTorqueEnabled",
                "Mode",
            ],
            "SpringConstraint" => &[
                "FreeLength",
                "Stiffness",
                "Damping",
                "Coils",
                "LimitsEnabled",
                "MaxLength",
                "MinLength",
                "MaxForce",
            ],
            "RopeConstraint" => &["Length", "Restitution", "Thickness", "WinchEnabled"],
            "RodConstraint" => &["Length", "Thickness", "LimitsEnabled"],
            "HingeConstraint" => &["ActuatorType", "AngularVelocity", "MotorMaxTorque", "LimitsEnabled", "LowerAngle", "UpperAngle"],
            "PrismaticConstraint" => &["ActuatorType", "Velocity", "MotorMaxForce", "LimitsEnabled", "LowerLimit", "UpperLimit"],
            "LinearVelocity" => &["VectorVelocity", "MaxForce", "LineDirection", "LineVelocity", "VelocityConstraintMode", "ForceLimitsEnabled", "RelativeTo"],
            "BodyVelocity" => &["Velocity", "MaxForce", "P"],
            "Humanoid" => &[
                "Health",
                "MaxHealth",
                "WalkSpeed",
                "JumpPower",
                "JumpHeight",
                "UseJumpPower",
                "HipHeight",
                "AutoRotate",
                "PlatformStand",
                "Sit",
                "RigType",
                "DisplayName",
            ],
            "Script" | "LocalScript" | "ModuleScript" => &["Disabled", "Enabled", "RunContext", "Source"],
            "LayerCollector" => &["Enabled", "ResetOnSpawn", "ZIndexBehavior"],
            "BillboardGui" => &["Adornee", "AlwaysOnTop", "Size", "StudsOffset", "MaxDistance"],
            "GuiObject" => &[
                "Active",
                "AnchorPoint",
                "AutomaticSize",
                "BackgroundColor3",
                "BackgroundTransparency",
                "BorderColor3",
                "BorderSizePixel",
                "ClipsDescendants",
                "LayoutOrder",
                "Position",
                "Rotation",
                "Size",
                "SizeConstraint",
                "Visible",
                "ZIndex",
            ],
            "TextLabel" | "TextButton" => &[
                "Text",
                "TextColor3",
                "TextSize",
                "TextScaled",
                "TextTransparency",
                "TextWrapped",
                "TextXAlignment",
                "TextYAlignment",
                "Font",
                "RichText",
            ],
            "TextBox" => &[
                "Text",
                "TextColor3",
                "TextSize",
                "TextScaled",
                "TextTransparency",
                "TextWrapped",
                "TextXAlignment",
                "TextYAlignment",
                "Font",
                "RichText",
                "PlaceholderText",
                "ClearTextOnFocus",
                "MultiLine",
                "TextEditable",
            ],
            "ImageLabel" | "ImageButton" => &["Image", "ImageColor3", "ImageTransparency", "ScaleType", "SliceScale"],
            "ScrollingFrame" => &["CanvasSize", "CanvasPosition", "ScrollBarThickness", "ScrollingEnabled", "AutomaticCanvasSize"],
            "UICorner" => &["CornerRadius"],
            "UIScale" => &["Scale"],
            "UIStroke" => &["Color", "Thickness", "Transparency", "Enabled"],
            "UIPadding" => &["PaddingTop", "PaddingBottom", "PaddingLeft", "PaddingRight"],
            "UIListLayout" | "UIPageLayout" => &["FillDirection", "HorizontalAlignment", "VerticalAlignment", "SortOrder", "Padding"],
            "UIAspectRatioConstraint" => &["AspectRatio", "AspectType", "DominantAxis"],
            "UISizeConstraint" => &["MaxSize", "MinSize"],
            "Tool" => &["CanBeDropped", "Enabled", "Grip", "ManualActivationOnly", "RequiresHandle", "ToolTip"],
            "Accessory" => &["AttachmentPoint", "AccessoryType"],
            "Sound" => &["SoundId", "Volume", "PlaybackSpeed", "Looped", "Playing", "TimePosition", "RollOffMaxDistance", "RollOffMinDistance"],
            "Animation" => &["AnimationId"],
            "StringValue" | "IntValue" | "NumberValue" | "BoolValue" | "ObjectValue" | "Vector3Value" | "CFrameValue" | "Color3Value" => &["Value"],
            "Camera" => &["CFrame", "Focus", "FieldOfView", "CameraType", "FieldOfViewMode"],
            "ProximityPrompt" => &["ActionText", "ObjectText", "HoldDuration", "MaxActivationDistance", "Enabled", "RequiresLineOfSight", "KeyboardKeyCode"],
            "ClickDetector" => &["MaxActivationDistance", "CursorIcon"],
            "Highlight" => &["Adornee", "Enabled", "FillColor", "FillTransparency", "OutlineColor", "OutlineTransparency"],
            _ => &[],
        }
    }

    fn should_skip_property(class_name: &str, key: &str, has_cframe_pose: bool) -> bool {
        if key.starts_with("__") {
            return true;
        }
        if matches!(
            key,
            "Name"
                | "ClassName"
                | "Parent"
                | "archivable"
                | "BrickColor"
                | "formFactorRaw"
                | "Health_XML"
                | "size_xml"
                | "isPlayerScript"
                | "AbsolutePosition"
                | "AbsoluteSize"
                | "AbsoluteRotation"
                | "AbsoluteCanvasSize"
                | "AbsoluteWindowSize"
                | "ContentBounds"
                | "TextBounds"
                | "TextFits"
                | "AssemblyMass"
                | "AssemblyRootPart"
                | "AssemblyCenterOfMass"
                | "SpecificGravity"
                | "Mass"
                | "CenterOfMass"
                | "ResizeIncrement"
                | "ResizeableFaces"
                | "RootPart"
                | "FloorMaterial"
                | "MoveDirection"
                | "ViewportSize"
                | "NetworkOwnerV3"
                | "DefinesCapabilities"
                | "Tags"
                | "Sandboxed"
                | "ScriptGuid"
                | "UniqueId"
                | "HistoryId"
                | "Capabilities"
                | "DataCost"
        ) {
            return true;
        }
        if has_cframe_pose
            && matches!(key, "Position" | "Orientation" | "Rotation" | "WorldPosition" | "WorldOrientation" | "WorldCFrame")
            && (class_has_ancestor(class_name, "BasePart") || class_has_ancestor(class_name, "Attachment"))
        {
            return true;
        }
        false
    }

    fn collect_node_property_keys(world: &World, id: &str, class_name: &str) -> BTreeSet<String> {
        let mut keys = BTreeSet::new();
        for ancestor in world::class_chain(class_name).iter() {
            for &prop in well_known_serializable_properties(ancestor) {
                keys.insert(prop.to_owned());
            }
        }
        world.nodes.with_node(id, |node| {
            if let Some(data) = &node.data {
                for k in data.local_overrides.keys() {
                    if !k.starts_with("__") {
                        keys.insert(if k == "archivable" { "Archivable".to_owned() } else { k.to_owned() });
                    }
                }
                for k in data.properties.keys() {
                    if !k.starts_with("__") {
                        keys.insert(if k == "archivable" { "Archivable".to_owned() } else { k.clone() });
                    }
                }
            }
            if let Some(projected) = &node.projected {
                for ancestor in world::class_chain(class_name).iter() {
                    if let Some(types) = projected.context().property_types().get(ancestor) {
                        for k in types.keys() {
                            if !k.starts_with("__") {
                                keys.insert(k.clone());
                            }
                        }
                    }
                }
            }
        });
        if let Some(classes) = world
            .snapshot
            .get("class_property_types")
            .and_then(Json::as_object)
        {
            for ancestor in world::class_chain(class_name).iter() {
                if let Some(items) = classes.get(ancestor).and_then(Json::as_object) {
                    for k in items.keys() {
                        if !k.starts_with("__") {
                            keys.insert(k.clone());
                        }
                    }
                }
            }
        }
        keys
    }

    fn push_checked(out: &mut String, piece: &str) -> mlua::Result<()> {
        if out.len().saturating_add(piece.len()) > xml_limit() {
            return Err(err(TOO_BIG));
        }
        out.push_str(piece);
        Ok(())
    }

    fn push_escaped(out: &mut String, text: &str) -> mlua::Result<()> {
        for ch in text.chars() {
            match ch {
                '&' => push_checked(out, "&amp;")?,
                '<' => push_checked(out, "&lt;")?,
                '>' => push_checked(out, "&gt;")?,
                '"' => push_checked(out, "&quot;")?,
                '\'' => push_checked(out, "&apos;")?,
                '\t' | '\n' | '\r' => {
                    if out.len() + 1 > xml_limit() {
                        return Err(err(TOO_BIG));
                    }
                    out.push(ch);
                }
                c if (c as u32) < 0x20 => {}
                c => {
                    if out.len() + c.len_utf8() > xml_limit() {
                        return Err(err(TOO_BIG));
                    }
                    out.push(c);
                }
            }
        }
        Ok(())
    }

    fn fmt_num(v: f64) -> String {
        if v.is_nan() {
            "NAN".to_owned()
        } else if v.is_infinite() {
            if v.is_sign_positive() {
                "INF".to_owned()
            } else {
                "-INF".to_owned()
            }
        } else if v == 0.0 {
            "0".to_owned()
        } else {
            v.to_string()
        }
    }

    fn json_f64(v: &Json) -> Option<f64> {
        if let Some(n) = v.as_f64() {
            return Some(n);
        }
        match v.get("$number").and_then(Json::as_str) {
            Some("nan") => Some(f64::NAN),
            Some("inf") => Some(f64::INFINITY),
            Some("-inf") => Some(f64::NEG_INFINITY),
            _ => None,
        }
    }

    fn parse_json_vec3(v: &Json) -> Option<[f64; 3]> {
        let arr = v.get("$vector3").and_then(Json::as_array)?;
        if arr.len() != 3 {
            return None;
        }
        Some([json_f64(&arr[0])?, json_f64(&arr[1])?, json_f64(&arr[2])?])
    }

    fn parse_json_cframe_pose(world: &World, id: &str, cf: &Json) -> Option<([f64; 3], [f64; 9])> {
        let inner = cf.get("$cframe")?;
        let pos = inner
            .get("position")
            .and_then(Json::as_array)
            .filter(|a| a.len() == 3)
            .and_then(|a| Some([json_f64(&a[0])?, json_f64(&a[1])?, json_f64(&a[2])?]))
            .or_else(|| {
                world::get_property_from_world(world, id, "Position")
                    .ok()
                    .and_then(|p| parse_json_vec3(&p))
            })?;
        let rot = if let Some(r) = inner.get("rotation").and_then(Json::as_array).filter(|a| a.len() == 9) {
            [
                json_f64(&r[0])?,
                json_f64(&r[1])?,
                json_f64(&r[2])?,
                json_f64(&r[3])?,
                json_f64(&r[4])?,
                json_f64(&r[5])?,
                json_f64(&r[6])?,
                json_f64(&r[7])?,
                json_f64(&r[8])?,
            ]
        } else {
            IDENTITY_ROT
        };
        Some((pos, rot))
    }

    fn decode_hex_utf8(hex: &str) -> Option<String> {
        if hex.len() % 2 != 0 {
            return None;
        }
        let mut bytes = Vec::with_capacity(hex.len() / 2);
        for pair in hex.as_bytes().chunks_exact(2) {
            let hi = (pair[0] as char).to_digit(16)? as u8;
            let lo = (pair[1] as char).to_digit(16)? as u8;
            bytes.push((hi << 4) | lo);
        }
        String::from_utf8(bytes).ok()
    }

    fn push_indent(out: &mut String, level: usize) -> mlua::Result<()> {
        for _ in 0..level {
            push_checked(out, "\t")?;
        }
        Ok(())
    }

    fn emit_cframe_components(
        out: &mut String,
        indent: usize,
        pos: [f64; 3],
        rot: [f64; 9],
    ) -> mlua::Result<()> {
        const LABELS: [&str; 12] = [
            "X", "Y", "Z", "R00", "R01", "R02", "R10", "R11", "R12", "R20", "R21", "R22",
        ];
        let vals = [
            pos[0], pos[1], pos[2], rot[0], rot[1], rot[2], rot[3], rot[4], rot[5], rot[6], rot[7],
            rot[8],
        ];
        for (tag, val) in LABELS.iter().zip(vals) {
            push_indent(out, indent)?;
            push_checked(out, "<")?;
            push_checked(out, tag)?;
            push_checked(out, ">")?;
            push_checked(out, &fmt_num(val))?;
            push_checked(out, "</")?;
            push_checked(out, tag)?;
            push_checked(out, ">\n")?;
        }
        Ok(())
    }

    fn emit_cframe_xml(
        out: &mut String,
        indent: usize,
        prop: &str,
        pos: [f64; 3],
        rot: [f64; 9],
    ) -> mlua::Result<()> {
        push_indent(out, indent)?;
        push_checked(out, "<CoordinateFrame name=\"")?;
        push_escaped(out, prop)?;
        push_checked(out, "\">\n")?;
        emit_cframe_components(out, indent + 1, pos, rot)?;
        push_indent(out, indent)?;
        push_checked(out, "</CoordinateFrame>\n")
    }

    fn emit_tag(out: &mut String, indent: usize, tag: &str, prop: &str, text: &str) -> mlua::Result<()> {
        push_indent(out, indent)?;
        push_checked(out, "<")?;
        push_checked(out, tag)?;
        push_checked(out, " name=\"")?;
        push_escaped(out, prop)?;
        push_checked(out, "\">")?;
        push_escaped(out, text)?;
        push_checked(out, "</")?;
        push_checked(out, tag)?;
        push_checked(out, ">\n")
    }

    /// The bytes of a string-like value: text, or `{"$bytes_hex": …}` when the bytes aren't
    /// valid UTF-8.
    fn value_bytes(val: &Json) -> Option<Vec<u8>> {
        if let Json::String(text) = val {
            return Some(text.as_bytes().to_vec());
        }
        let hex = val.get("$bytes_hex")?.as_str()?;
        if hex.len() % 2 != 0 {
            return None;
        }
        hex.as_bytes()
            .chunks_exact(2)
            .map(|pair| {
                let hi = (pair[0] as char).to_digit(16)?;
                let lo = (pair[1] as char).to_digit(16)?;
                Some(((hi << 4) | lo) as u8)
            })
            .collect()
    }

    /// The address of a content value: text, or `{"$content": {"uri_hex": …}}`. `None` when
    /// it is empty.
    fn content_uri(val: &Json) -> Option<String> {
        let uri = match val {
            Json::String(text) => text.clone(),
            _ => decode_hex_utf8(val.get("$content")?.get("uri_hex")?.as_str()?)?,
        };
        (!uri.is_empty()).then_some(uri)
    }

    fn whole_number(val: &Json) -> Option<i64> {
        if let Some(n) = val.as_i64() {
            return Some(n);
        }
        let n = json_f64(val)?;
        n.is_finite().then(|| n.round() as i64)
    }

    /// An enum item's number: `{"$enum": {"value": n}}`, or a plain number.
    fn enum_number(val: &Json) -> Option<i64> {
        val.get("$enum")
            .and_then(|item| item.get("value"))
            .and_then(Json::as_i64)
            .or_else(|| whole_number(val))
    }

    fn json_f64_list<const N: usize>(val: &Json) -> Option<[f64; N]> {
        let items = val.as_array().filter(|a| a.len() == N)?;
        let mut out = [0.0; N];
        for (slot, item) in out.iter_mut().zip(items) {
            *slot = json_f64(item)?;
        }
        Some(out)
    }

    /// Writes one property as the type Studio expects for it (`kind`). A value that can't be
    /// written as that type is left out: a missing property loads as its default, but one
    /// saved under the wrong type makes Studio reject the whole file.
    #[allow(clippy::too_many_arguments)]
    fn emit_property_xml(
        out: &mut String,
        indent: usize,
        world: &World,
        node_id: &str,
        prop: &str,
        kind: Kind,
        val: &Json,
        referent_map: &HashMap<String, String>,
        shared: &mut SharedStrings,
    ) -> mlua::Result<()> {
        match kind {
            Kind::Bool => match val {
                Json::Bool(flag) => emit_tag(out, indent, "bool", prop, if *flag { "true" } else { "false" }),
                _ => Ok(()),
            },
            Kind::Int | Kind::BrickColor => match whole_number(val) {
                Some(n) => {
                    let n = n.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
                    emit_tag(out, indent, "int", prop, &n.to_string())
                }
                None => Ok(()),
            },
            Kind::Int64 => match whole_number(val) {
                Some(n) => emit_tag(out, indent, "int64", prop, &n.to_string()),
                None => Ok(()),
            },
            Kind::Float | Kind::Double => match json_f64(val) {
                Some(n) => {
                    let tag = if kind == Kind::Float { "float" } else { "double" };
                    emit_tag(out, indent, tag, prop, &fmt_num(n))
                }
                None => Ok(()),
            },
            Kind::Token => match enum_number(val) {
                Some(n) => emit_tag(out, indent, "token", prop, &n.to_string()),
                None => Ok(()),
            },
            Kind::Str => match val {
                Json::String(text) => emit_tag(out, indent, "string", prop, text),
                _ => Ok(()),
            },
            Kind::Protected => match val {
                Json::String(text) => emit_tag(out, indent, "ProtectedString", prop, text),
                _ => Ok(()),
            },
            Kind::Content | Kind::ContentId => {
                // An empty address is left out, so it can't clear the one its twin carries
                // (MeshId next to MeshContent, for example).
                let Some(uri) = content_uri(val) else {
                    return Ok(());
                };
                let inner = if kind == Kind::Content { "uri" } else { "url" };
                push_indent(out, indent)?;
                push_checked(out, "<Content name=\"")?;
                push_escaped(out, prop)?;
                push_checked(out, "\"><")?;
                push_checked(out, inner)?;
                push_checked(out, ">")?;
                push_escaped(out, &uri)?;
                push_checked(out, "</")?;
                push_checked(out, inner)?;
                push_checked(out, "></Content>\n")
            }
            Kind::Binary => match value_bytes(val).filter(|bytes| !bytes.is_empty()) {
                Some(bytes) => emit_tag(out, indent, "BinaryString", prop, &studio_schema::base64(&bytes)),
                None => Ok(()),
            },
            Kind::Shared if shared.skipped() => Ok(()),
            Kind::Shared => match value_bytes(val).filter(|bytes| !bytes.is_empty()) {
                Some(bytes) => {
                    let key = shared.add(&bytes);
                    emit_tag(out, indent, "SharedString", prop, &key)
                }
                None => Ok(()),
            },
            Kind::Vector3 => {
                if let Some([x, y, z]) = parse_json_vec3(val) {
                    push_indent(out, indent)?;
                    push_checked(out, "<Vector3 name=\"")?;
                    push_escaped(out, prop)?;
                    push_checked(out, "\"><X>")?;
                    push_checked(out, &fmt_num(x))?;
                    push_checked(out, "</X><Y>")?;
                    push_checked(out, &fmt_num(y))?;
                    push_checked(out, "</Y><Z>")?;
                    push_checked(out, &fmt_num(z))?;
                    push_checked(out, "</Z></Vector3>\n")?;
                }
                Ok(())
            }
            Kind::Vector2 => {
                if let Some([x, y]) = val.get("$vector2").and_then(json_f64_list::<2>) {
                    push_indent(out, indent)?;
                    push_checked(out, "<Vector2 name=\"")?;
                    push_escaped(out, prop)?;
                    push_checked(out, "\"><X>")?;
                    push_checked(out, &fmt_num(x))?;
                    push_checked(out, "</X><Y>")?;
                    push_checked(out, &fmt_num(y))?;
                    push_checked(out, "</Y></Vector2>\n")?;
                }
                Ok(())
            }
            Kind::Color3 => {
                if let Some([r, g, b]) = val.get("$color3").and_then(json_f64_list::<3>) {
                    push_indent(out, indent)?;
                    push_checked(out, "<Color3 name=\"")?;
                    push_escaped(out, prop)?;
                    push_checked(out, "\"><R>")?;
                    push_checked(out, &fmt_num(r))?;
                    push_checked(out, "</R><G>")?;
                    push_checked(out, &fmt_num(g))?;
                    push_checked(out, "</G><B>")?;
                    push_checked(out, &fmt_num(b))?;
                    push_checked(out, "</B></Color3>\n")?;
                }
                Ok(())
            }
            Kind::Color3U8 => {
                // One integer: opaque alpha, then red, green and blue bytes.
                if let Some(rgb) = val.get("$color3").and_then(json_f64_list::<3>) {
                    let [r, g, b] = rgb.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u32);
                    let packed = 0xFF00_0000u32 | (r << 16) | (g << 8) | b;
                    emit_tag(out, indent, "Color3uint8", prop, &packed.to_string())?;
                }
                Ok(())
            }
            Kind::CFrame => {
                if let Some((pos, rot)) = parse_json_cframe_pose(world, node_id, val) {
                    emit_cframe_xml(out, indent, prop, pos, rot)?;
                }
                Ok(())
            }
            Kind::OptionalCFrame => {
                if let Some((pos, rot)) = parse_json_cframe_pose(world, node_id, val) {
                    push_indent(out, indent)?;
                    push_checked(out, "<OptionalCoordinateFrame name=\"")?;
                    push_escaped(out, prop)?;
                    push_checked(out, "\">\n")?;
                    push_indent(out, indent + 1)?;
                    push_checked(out, "<CFrame>\n")?;
                    emit_cframe_components(out, indent + 2, pos, rot)?;
                    push_indent(out, indent + 1)?;
                    push_checked(out, "</CFrame>\n")?;
                    push_indent(out, indent)?;
                    push_checked(out, "</OptionalCoordinateFrame>\n")?;
                }
                Ok(())
            }
            Kind::UDim2 => {
                let axes = val.get("$udim2").and_then(Json::as_array).filter(|a| a.len() == 2);
                let x = axes.and_then(|a| a[0].get("$udim")).and_then(json_f64_list::<2>);
                let y = axes.and_then(|a| a[1].get("$udim")).and_then(json_f64_list::<2>);
                if let (Some([xs, xo]), Some([ys, yo])) = (x, y) {
                    push_indent(out, indent)?;
                    push_checked(out, "<UDim2 name=\"")?;
                    push_escaped(out, prop)?;
                    push_checked(out, "\"><XS>")?;
                    push_checked(out, &fmt_num(xs))?;
                    push_checked(out, "</XS><XO>")?;
                    push_checked(out, &(xo.trunc() as i32).to_string())?;
                    push_checked(out, "</XO><YS>")?;
                    push_checked(out, &fmt_num(ys))?;
                    push_checked(out, "</YS><YO>")?;
                    push_checked(out, &(yo.trunc() as i32).to_string())?;
                    push_checked(out, "</YO></UDim2>\n")?;
                }
                Ok(())
            }
            Kind::UDim => {
                if let Some([scale, offset]) = val.get("$udim").and_then(json_f64_list::<2>) {
                    push_indent(out, indent)?;
                    push_checked(out, "<UDim name=\"")?;
                    push_escaped(out, prop)?;
                    push_checked(out, "\"><S>")?;
                    push_checked(out, &fmt_num(scale))?;
                    push_checked(out, "</S><O>")?;
                    push_checked(out, &(offset.trunc() as i32).to_string())?;
                    push_checked(out, "</O></UDim>\n")?;
                }
                Ok(())
            }
            Kind::Ref => {
                let Some(target) = val.get("$ref") else {
                    return Ok(());
                };
                let referent = target
                    .as_str()
                    .and_then(|id| referent_map.get(id))
                    .map(String::as_str)
                    .unwrap_or("null");
                emit_tag(out, indent, "Ref", prop, referent)
            }
        }
    }

    fn emit_serial_node(
        out: &mut String,
        indent: usize,
        world: &World,
        node: &SerialNode,
        referent_map: &HashMap<String, String>,
        decompiled: &HashMap<String, String>,
        schema: &StudioSchema,
        shared: &mut SharedStrings,
    ) -> mlua::Result<()> {
        push_indent(out, indent)?;
        push_checked(out, "<Item class=\"")?;
        push_escaped(out, &node.class_name)?;
        push_checked(out, "\" referent=\"")?;
        push_escaped(out, &node.referent)?;
        push_checked(out, "\">\n")?;

        push_indent(out, indent + 1)?;
        push_checked(out, "<Properties>\n")?;

        push_indent(out, indent + 2)?;
        push_checked(out, "<string name=\"Name\">")?;
        push_escaped(out, &node.name)?;
        push_checked(out, "</string>\n")?;

        if let Some(id) = &node.id {
            let class_name = node.class_name.as_str();
            let cframe_pose = if class_has_ancestor(class_name, "BasePart")
                || class_has_ancestor(class_name, "Attachment")
            {
                world::get_property_from_world(world, id, "CFrame")
                    .ok()
                    .and_then(|cf| parse_json_cframe_pose(world, id, &cf))
                    .or_else(|| {
                        world::get_property_from_world(world, id, "Position")
                            .ok()
                            .and_then(|p| parse_json_vec3(&p))
                            .map(|pos| (pos, IDENTITY_ROT))
                    })
            } else {
                None
            };

            if let Some((pos, rot)) = cframe_pose {
                emit_cframe_xml(out, indent + 2, "CFrame", pos, rot)?;
            }

            if is_script_class(class_name) {
                let source_str = if let Some(src) = decompiled.get(id) {
                    src.clone()
                } else {
                    match world::get_property_from_world(world, id, "Source") {
                        Ok(Json::String(s))
                            if !crate::rust_host::lifecycle::looks_like_bytecode(s.as_bytes()) =>
                        {
                            s
                        }
                        _ => String::new(),
                    }
                };
                push_indent(out, indent + 2)?;
                push_checked(out, "<ProtectedString name=\"Source\">")?;
                push_escaped(out, &source_str)?;
                push_checked(out, "</ProtectedString>\n")?;
            }

            // A class newer than the table is saved with its nearest known ancestor's
            // properties.
            let chain = world::class_chain(class_name);
            let schema_class = if schema.knows_class(class_name) {
                class_name
            } else {
                chain
                    .iter()
                    .map(String::as_str)
                    .find(|class| schema.knows_class(class))
                    .unwrap_or(class_name)
            };
            let candidate_keys = collect_node_property_keys(world, id, class_name);
            let mut written: HashSet<&str> = HashSet::new();
            for prop in &candidate_keys {
                if prop == "CFrame" && cframe_pose.is_some() {
                    continue;
                }
                if prop == "Source" && is_script_class(class_name) {
                    continue;
                }
                if should_skip_property(class_name, prop, cframe_pose.is_some()) {
                    continue;
                }
                // Only what Studio loads, under the name and type it loads it as.
                let name = studio_schema::saved_name(prop);
                let Some(kind) = schema.kind(schema_class, name) else {
                    continue;
                };
                if written.contains(name) {
                    continue;
                }
                if let Ok(val) = world::get_property_from_world(world, id, prop) {
                    let before = out.len();
                    emit_property_xml(out, indent + 2, world, id, name, kind, &val, referent_map, shared)?;
                    if out.len() > before {
                        written.insert(name);
                    }
                }
            }
        }

        push_indent(out, indent + 1)?;
        push_checked(out, "</Properties>\n")?;

        for child in &node.children {
            emit_serial_node(out, indent + 1, world, child, referent_map, decompiled, schema, shared)?;
        }

        push_indent(out, indent)?;
        push_checked(out, "</Item>\n")
    }

    /// The XML for an instance and its descendants. The flag is true when SharedString data
    /// (mesh, union and collision data) had to be left out for the file to fit the size limit.
    pub(super) fn serialize_hierarchy(
        world: &World,
        target_id: &str,
        opts: &SaveOptions,
        decompiled: &HashMap<String, String>,
    ) -> mlua::Result<(String, bool)> {
        let (roots, referent_map) = build_serial_tree(world, target_id, opts)?;
        if opts.shared_strings {
            match write_document(world, &roots, &referent_map, decompiled, SharedStrings::default()) {
                Err(error) if error.to_string().contains(TOO_BIG) => {}
                result => return result.map(|xml| (xml, false)),
            }
        }
        let xml = write_document(world, &roots, &referent_map, decompiled, SharedStrings::skipping())?;
        Ok((xml, opts.shared_strings))
    }

    fn write_document(
        world: &World,
        roots: &[SerialNode],
        referent_map: &HashMap<String, String>,
        decompiled: &HashMap<String, String>,
        mut shared: SharedStrings,
    ) -> mlua::Result<String> {
        let mut out = String::with_capacity(1024);
        push_checked(
            &mut out,
            "<roblox xmlns:xmime=\"http://www.w3.org/2005/05/xmlmime\" version=\"4\">\n",
        )?;
        push_checked(&mut out, "\t<External>null</External>\n")?;
        push_checked(&mut out, "\t<External>nil</External>\n")?;
        let schema = StudioSchema::load();
        for root in roots {
            emit_serial_node(&mut out, 1, world, root, referent_map, decompiled, &schema, &mut shared)?;
        }
        // SharedString values, once each, after the instances that refer to them.
        if !shared.is_empty() {
            push_checked(&mut out, "\t<SharedStrings>\n")?;
            for (key, data) in shared.iter() {
                push_checked(&mut out, "\t\t<SharedString md5=\"")?;
                push_checked(&mut out, key)?;
                push_checked(&mut out, "\">")?;
                push_checked(&mut out, data)?;
                push_checked(&mut out, "</SharedString>\n")?;
            }
            push_checked(&mut out, "\t</SharedStrings>\n")?;
        }
        push_checked(&mut out, "</roblox>\n")?;
        Ok(out)
    }

    // ---- XML Parser & Instance Loader for DataModel:GetObjects / GetObjects ----

    enum XmlPropValue {
        Str(String),
        ProtectedStr(String),
        Content(Option<String>),
        Bool(bool),
        Int(i64),
        Float(f64),
        Token(i64),
        Vec3([f64; 3]),
        Vec2([f64; 2]),
        Color3([f64; 3]),
        CFrame([f64; 3], [f64; 9]),
        UDim2(f64, i32, f64, i32),
        UDim(f64, i32),
        Ref(Option<String>),
    }

    struct ParsedItem {
        class_name: String,
        referent: Option<String>,
        properties: Vec<(String, XmlPropValue)>,
        children: Vec<ParsedItem>,
    }

    struct XmlNode {
        tag: String,
        attrs: Vec<(String, String)>,
        text: String,
        children: Vec<XmlNode>,
    }

    impl XmlNode {
        fn attr(&self, name: &str) -> Option<&str> {
            self.attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }

        fn child_text(&self, tag: &str) -> Option<&str> {
            self.children
                .iter()
                .find(|c| c.tag.eq_ignore_ascii_case(tag))
                .map(|c| c.text.trim())
        }

        fn child_f64(&self, tag: &str) -> Option<f64> {
            parse_xml_float(self.child_text(tag)?)
        }
    }

    fn parse_xml_float(raw: &str) -> Option<f64> {
        let s = raw.trim();
        match s.to_ascii_uppercase().as_str() {
            "INF" | "+INF" | "INFINITY" => Some(f64::INFINITY),
            "-INF" | "-INFINITY" => Some(f64::NEG_INFINITY),
            "NAN" | "-NAN" => Some(f64::NAN),
            _ => s.parse::<f64>().ok(),
        }
    }

    fn unescape_xml(input: &str) -> String {
        if !input.contains('&') {
            return input.to_owned();
        }
        let mut out = String::with_capacity(input.len());
        let bytes = input.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'&' {
                if let Some(rel_end) = input[i + 1..].find(';') {
                    let entity = &input[i + 1..i + 1 + rel_end];
                    let decoded = match entity {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                            u32::from_str_radix(&entity[2..], 16)
                                .ok()
                                .and_then(char::from_u32)
                        }
                        _ if entity.starts_with('#') => entity[1..]
                            .parse::<u32>()
                            .ok()
                            .and_then(char::from_u32),
                        _ => None,
                    };
                    if let Some(ch) = decoded {
                        out.push(ch);
                        i += rel_end + 2;
                        continue;
                    }
                }
            }
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    struct XmlParser<'a> {
        src: &'a str,
        pos: usize,
        element_count: usize,
    }

    impl<'a> XmlParser<'a> {
        fn new(src: &'a str) -> Self {
            Self {
                src,
                pos: 0,
                element_count: 0,
            }
        }

        fn rest(&self) -> &'a str {
            &self.src[self.pos..]
        }

        fn skip_ws_and_misc(&mut self) -> mlua::Result<()> {
            loop {
                let r = self.rest();
                let trimmed = r.trim_start();
                self.pos += r.len() - trimmed.len();
                let r = self.rest();
                if r.starts_with("<!--") {
                    let end = r[4..]
                        .find("-->")
                        .ok_or_else(|| err("unterminated XML comment"))?;
                    self.pos += 4 + end + 3;
                } else if r.starts_with("<?") {
                    let end = r[2..]
                        .find("?>")
                        .ok_or_else(|| err("unterminated XML processing instruction"))?;
                    self.pos += 2 + end + 2;
                } else if r.starts_with("<!DOCTYPE") || r.starts_with("<!doctype") {
                    let end = r
                        .find('>')
                        .ok_or_else(|| err("unterminated XML DOCTYPE"))?;
                    self.pos += end + 1;
                } else {
                    break;
                }
            }
            Ok(())
        }

        fn read_name(&mut self) -> mlua::Result<&'a str> {
            let r = self.rest();
            let end = r
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '=' | '>' | '/' | '<' | '"' | '\'')
                })
                .unwrap_or(r.len());
            if end == 0 {
                return Err(err("expected XML identifier"));
            }
            let name = &r[..end];
            self.pos += end;
            Ok(name)
        }

        fn skip_inline_ws(&mut self) {
            let r = self.rest();
            let trimmed = r.trim_start();
            self.pos += r.len() - trimmed.len();
        }

        fn parse_element(&mut self, depth: usize) -> mlua::Result<XmlNode> {
            if depth > MAX_XML_DEPTH {
                return Err(err("Roblox XML nesting depth limit exceeded"));
            }
            self.element_count += 1;
            if self.element_count > MAX_XML_NODES * 32 {
                return Err(err("Roblox XML element limit exceeded"));
            }
            self.skip_ws_and_misc()?;
            if !self.rest().starts_with('<') || self.rest().starts_with("</") {
                return Err(err("expected XML start tag"));
            }
            self.pos += 1;
            let tag = self.read_name()?.to_owned();
            let mut attrs = Vec::new();
            loop {
                self.skip_inline_ws();
                let r = self.rest();
                if r.starts_with("/>") {
                    self.pos += 2;
                    return Ok(XmlNode {
                        tag,
                        attrs,
                        text: String::new(),
                        children: Vec::new(),
                    });
                }
                if r.starts_with('>') {
                    self.pos += 1;
                    break;
                }
                if r.is_empty() {
                    return Err(err("unexpected EOF in XML start tag"));
                }
                let attr_name = self.read_name()?.to_owned();
                self.skip_inline_ws();
                if !self.rest().starts_with('=') {
                    return Err(err("expected '=' after XML attribute name"));
                }
                self.pos += 1;
                self.skip_inline_ws();
                let quote = self
                    .rest()
                    .chars()
                    .next()
                    .filter(|&c| c == '"' || c == '\'')
                    .ok_or_else(|| err("expected quoted XML attribute value"))?;
                self.pos += 1;
                let end_q = self
                    .rest()
                    .find(quote)
                    .ok_or_else(|| err("unterminated XML attribute value"))?;
                let raw_val = &self.rest()[..end_q];
                self.pos += end_q + 1;
                attrs.push((attr_name, unescape_xml(raw_val)));
            }

            let mut text = String::new();
            let mut children = Vec::new();
            loop {
                let r = self.rest();
                if r.is_empty() {
                    return Err(err(format!("unclosed XML tag <{tag}>")));
                }
                if r.starts_with("<![CDATA[") {
                    let end = r[9..]
                        .find("]]>")
                        .ok_or_else(|| err("unterminated XML CDATA section"))?;
                    text.push_str(&r[9..9 + end]);
                    self.pos += 9 + end + 3;
                } else if r.starts_with("<!--") {
                    let end = r[4..]
                        .find("-->")
                        .ok_or_else(|| err("unterminated XML comment"))?;
                    self.pos += 4 + end + 3;
                } else if r.starts_with("</") {
                    self.pos += 2;
                    let close_tag = self.read_name()?;
                    self.skip_inline_ws();
                    if close_tag != tag || !self.rest().starts_with('>') {
                        return Err(err(format!(
                            "mismatched XML closing tag: expected </{tag}>, got </{close_tag}>"
                        )));
                    }
                    self.pos += 1;
                    break;
                } else if r.starts_with('<') {
                    children.push(self.parse_element(depth + 1)?);
                } else {
                    let next_lt = r.find('<').unwrap_or(r.len());
                    text.push_str(&unescape_xml(&r[..next_lt]));
                    self.pos += next_lt;
                }
            }

            Ok(XmlNode {
                tag,
                attrs,
                text,
                children,
            })
        }
    }

    fn decode_xml_prop(prop_node: &XmlNode) -> Option<(String, XmlPropValue)> {
        let name = prop_node.attr("name")?.to_owned();
        let tag = prop_node.tag.as_str();
        let val = match tag {
            "string" => XmlPropValue::Str(prop_node.text.clone()),
            // Base64. Kept when the bytes are text; other bytes have no value to load into.
            "BinaryString" => XmlPropValue::Str(
                studio_schema::base64_decode(&prop_node.text).and_then(|bytes| String::from_utf8(bytes).ok())?,
            ),
            "ProtectedString" => XmlPropValue::ProtectedStr(prop_node.text.clone()),
            "Content" => {
                let url = prop_node
                    .children
                    .iter()
                    .find(|c| c.tag.eq_ignore_ascii_case("url") || c.tag.eq_ignore_ascii_case("uri"))
                    .map(|c| c.text.clone())
                    .or_else(|| {
                        let t = prop_node.text.trim();
                        (!t.is_empty() && t != "null").then(|| t.to_owned())
                    });
                XmlPropValue::Content(url)
            }
            "bool" => {
                let b = match prop_node.text.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return None,
                };
                XmlPropValue::Bool(b)
            }
            "int" | "int64" => XmlPropValue::Int(prop_node.text.trim().parse::<i64>().ok()?),
            "float" | "double" => XmlPropValue::Float(parse_xml_float(&prop_node.text)?),
            "token" => XmlPropValue::Token(prop_node.text.trim().parse::<i64>().ok()?),
            "Vector3" => XmlPropValue::Vec3([
                prop_node.child_f64("X")?,
                prop_node.child_f64("Y")?,
                prop_node.child_f64("Z")?,
            ]),
            "Vector2" => XmlPropValue::Vec2([prop_node.child_f64("X")?, prop_node.child_f64("Y")?]),
            "Color3" => {
                if let (Some(r), Some(g), Some(b)) = (
                    prop_node.child_f64("R"),
                    prop_node.child_f64("G"),
                    prop_node.child_f64("B"),
                ) {
                    XmlPropValue::Color3([r, g, b])
                } else if let Ok(packed) = prop_node.text.trim().parse::<u32>() {
                    let r = ((packed >> 16) & 0xFF) as f64 / 255.0;
                    let g = ((packed >> 8) & 0xFF) as f64 / 255.0;
                    let b = (packed & 0xFF) as f64 / 255.0;
                    XmlPropValue::Color3([r, g, b])
                } else {
                    return None;
                }
            }
            "Color3uint8" => {
                let packed = prop_node.text.trim().parse::<u32>().ok()?;
                let r = ((packed >> 16) & 0xFF) as f64 / 255.0;
                let g = ((packed >> 8) & 0xFF) as f64 / 255.0;
                let b = (packed & 0xFF) as f64 / 255.0;
                XmlPropValue::Color3([r, g, b])
            }
            "CoordinateFrame" => {
                let pos = [
                    prop_node.child_f64("X")?,
                    prop_node.child_f64("Y")?,
                    prop_node.child_f64("Z")?,
                ];
                let rot = if let (
                    Some(r00),
                    Some(r01),
                    Some(r02),
                    Some(r10),
                    Some(r11),
                    Some(r12),
                    Some(r20),
                    Some(r21),
                    Some(r22),
                ) = (
                    prop_node.child_f64("R00"),
                    prop_node.child_f64("R01"),
                    prop_node.child_f64("R02"),
                    prop_node.child_f64("R10"),
                    prop_node.child_f64("R11"),
                    prop_node.child_f64("R12"),
                    prop_node.child_f64("R20"),
                    prop_node.child_f64("R21"),
                    prop_node.child_f64("R22"),
                ) {
                    [r00, r01, r02, r10, r11, r12, r20, r21, r22]
                } else {
                    IDENTITY_ROT
                };
                XmlPropValue::CFrame(pos, rot)
            }
            "UDim2" => {
                if let (Some(xs), Some(xo), Some(ys), Some(yo)) = (
                    prop_node.child_f64("XS"),
                    prop_node.child_text("XO").and_then(|s| s.parse::<i32>().ok()),
                    prop_node.child_f64("YS"),
                    prop_node.child_text("YO").and_then(|s| s.parse::<i32>().ok()),
                ) {
                    XmlPropValue::UDim2(xs, xo, ys, yo)
                } else {
                    let x_node = prop_node.children.iter().find(|c| c.tag == "X")?;
                    let y_node = prop_node.children.iter().find(|c| c.tag == "Y")?;
                    let xs = x_node.child_f64("S")?;
                    let xo = x_node.child_text("O")?.parse::<i32>().ok()?;
                    let ys = y_node.child_f64("S")?;
                    let yo = y_node.child_text("O")?.parse::<i32>().ok()?;
                    XmlPropValue::UDim2(xs, xo, ys, yo)
                }
            }
            "UDim" => {
                let s = prop_node.child_f64("S")?;
                let o = prop_node.child_text("O")?.parse::<i32>().ok()?;
                XmlPropValue::UDim(s, o)
            }
            "Ref" => {
                let t = prop_node.text.trim();
                let target = (!t.is_empty() && t != "null" && t != "nil").then(|| t.to_owned());
                XmlPropValue::Ref(target)
            }
            _ => return None,
        };
        Some((name, val))
    }

    fn convert_item_node(
        node: &XmlNode,
        item_counter: &mut usize,
        depth: usize,
    ) -> mlua::Result<ParsedItem> {
        if depth > MAX_XML_DEPTH {
            return Err(err("Roblox XML Item depth limit exceeded"));
        }
        *item_counter += 1;
        if *item_counter > MAX_XML_NODES {
            return Err(err("Roblox XML Item count exceeds 50000 limit"));
        }
        let class_name = node
            .attr("class")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| err("Roblox XML <Item> missing class attribute"))?
            .to_owned();
        let referent = node
            .attr("referent")
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let mut properties = Vec::new();
        let mut children = Vec::new();
        for child in &node.children {
            if child.tag == "Properties" {
                for prop_el in &child.children {
                    if let Some(decoded) = decode_xml_prop(prop_el) {
                        properties.push(decoded);
                    }
                }
            } else if child.tag == "Item" {
                children.push(convert_item_node(child, item_counter, depth + 1)?);
            }
        }
        Ok(ParsedItem {
            class_name,
            referent,
            properties,
            children,
        })
    }

    fn parse_rbx_xml_document(bytes: &[u8]) -> mlua::Result<Vec<ParsedItem>> {
        if bytes.len() > MAX_XML_BYTES {
            return Err(err("Roblox XML file exceeds 96 MiB limit"));
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| err("Roblox XML file is not valid UTF-8"))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut parser = XmlParser::new(text);
        let root = parser.parse_element(0)?;
        if root.tag != "roblox" {
            return Err(err("expected <roblox> root element in model XML"));
        }
        let mut item_counter = 0usize;
        let mut roots = Vec::new();
        for child in &root.children {
            if child.tag == "Item" {
                roots.push(convert_item_node(child, &mut item_counter, 0)?);
            }
        }
        Ok(roots)
    }

    fn canonicalize_loaded_prop<'a>(class_name: &str, raw_name: &'a str) -> &'a str {
        match raw_name {
            "archivable" => "Archivable",
            "size" if class_has_ancestor(class_name, "BasePart") => "Size",
            "shape" if class_has_ancestor(class_name, "Part") => "Shape",
            "color" | "Color3uint8" if class_has_ancestor(class_name, "BasePart") => "Color",
            "Health_XML" if class_name == "Humanoid" => "Health",
            "size_xml" if class_name == "Fire" => "Size",
            other => other,
        }
    }

    fn resolve_enum_type_for_property(class_name: &str, prop: &str) -> Option<String> {
        if let Ok((def, _)) = world::constructor_default(class_name, prop) {
            if let Some(enum_type) = def.get("$enum").and_then(|v| v.get("type")).and_then(Json::as_str) {
                return Some(enum_type.to_owned());
            }
        }
        let fallback = match prop {
            "Material" => "Material",
            "Shape" => "PartType",
            "RigType" => "HumanoidRigType",
            "ZIndexBehavior" => "ZIndexBehavior",
            "TextXAlignment" => "TextXAlignment",
            "TextYAlignment" => "TextYAlignment",
            "Font" => "Font",
            "ScaleType" => "ScaleType",
            "FillDirection" => "FillDirection",
            "HorizontalAlignment" => "HorizontalAlignment",
            "VerticalAlignment" => "VerticalAlignment",
            "SortOrder" => "SortOrder",
            "AspectType" => "AspectType",
            "DominantAxis" => "DominantAxis",
            "SizeConstraint" => "SizeConstraint",
            "AutomaticSize" => "AutomaticSize",
            "CameraType" => "CameraType",
            "FieldOfViewMode" => "FieldOfViewMode",
            "RunContext" => "RunContext",
            "AccessoryType" => "AccessoryType",
            "ActuatorType" => "ActuatorType",
            "VelocityConstraintMode" => "VelocityConstraintMode",
            _ => return None,
        };
        Some(fallback.to_owned())
    }

    fn prop_priority(name: &str) -> u8 {
        match name {
            "Name" => 0,
            "Shape" | "Size" => 1,
            "Position" => 2,
            "CFrame" => 3,
            _ => 4,
        }
    }

    fn json_num_safe(v: f64) -> Json {
        if v.is_finite() {
            serde_json::Number::from_f64(v)
                .map(Json::Number)
                .unwrap_or(Json::Null)
        } else {
            let tag = if v.is_nan() {
                "nan"
            } else if v.is_sign_positive() {
                "inf"
            } else {
                "-inf"
            };
            json!({ "$number": tag })
        }
    }

    fn encode_hex_bytes(bytes: &[u8]) -> String {
        const LUT: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            out.push(LUT[(b >> 4) as usize] as char);
            out.push(LUT[(b & 0x0f) as usize] as char);
        }
        out
    }

    fn apply_scalar_prop(
        lua: &Lua,
        ctx: &WorldRef,
        inst_id: &str,
        inst_ud: &AnyUserData,
        actual_class: &str,
        raw_prop: &str,
        val: &XmlPropValue,
    ) -> mlua::Result<()> {
        let prop = canonicalize_loaded_prop(actual_class, raw_prop);
        if matches!(
            prop,
            "ClassName" | "Parent" | "AttributesSerialize" | "Tags" | "UniqueId" | "HistoryId" | "Capabilities"
        ) {
            return Ok(());
        }
        if prop == "Name" {
            if let XmlPropValue::Str(s) | XmlPropValue::ProtectedStr(s) = val {
                world::set_property(lua, ctx, inst_id, "Name", Json::String(s.clone()))?;
            }
            return Ok(());
        }
        if prop == "Source" && is_script_class(actual_class) {
            if let XmlPropValue::Str(s) | XmlPropValue::ProtectedStr(s) = val {
                world::set_property(lua, ctx, inst_id, "Source", Json::String(s.clone()))?;
            }
            return Ok(());
        }

        let json_val = match val {
            XmlPropValue::Str(s) | XmlPropValue::ProtectedStr(s) => Json::String(s.clone()),
            XmlPropValue::Content(url_opt) => {
                let expects_content_ud = world::constructor_default(actual_class, prop)
                    .ok()
                    .is_some_and(|(d, _)| d.get("$content").is_some());
                if expects_content_ud {
                    match url_opt.as_deref().filter(|u| !u.is_empty()) {
                        Some(u) => json!({
                            "$content": {
                                "source_type": 1,
                                "uri_hex": encode_hex_bytes(u.as_bytes()),
                            }
                        }),
                        None => json!({ "$content": { "source_type": 0 } }),
                    }
                } else {
                    Json::String(url_opt.clone().unwrap_or_default())
                }
            }
            XmlPropValue::Bool(b) => Json::Bool(*b),
            XmlPropValue::Int(i) => Json::from(*i),
            XmlPropValue::Float(f) => json_num_safe(*f),
            XmlPropValue::Token(tok) => {
                let Some(enum_type) = resolve_enum_type_for_property(actual_class, prop) else {
                    return Ok(());
                };
                json!({ "$enum": { "type": enum_type, "value": *tok } })
            }
            XmlPropValue::Vec3([x, y, z]) => {
                json!({ "$vector3": [json_num_safe(*x), json_num_safe(*y), json_num_safe(*z)] })
            }
            XmlPropValue::Vec2([x, y]) => {
                json!({ "$vector2": [json_num_safe(*x), json_num_safe(*y)] })
            }
            XmlPropValue::Color3([r, g, b]) => {
                json!({
                    "$color3": [
                        json_num_safe(r.clamp(0.0, 1.0)),
                        json_num_safe(g.clamp(0.0, 1.0)),
                        json_num_safe(b.clamp(0.0, 1.0)),
                    ]
                })
            }
            XmlPropValue::CFrame(pos, rot) => {
                json!({
                    "$cframe": {
                        "position": pos.map(json_num_safe),
                        "rotation": rot.map(json_num_safe),
                    }
                })
            }
            XmlPropValue::UDim2(xs, xo, ys, yo) => {
                json!({
                    "$udim2": [
                        { "$udim": [json_num_safe(*xs), *xo] },
                        { "$udim": [json_num_safe(*ys), *yo] },
                    ]
                })
            }
            XmlPropValue::UDim(s, o) => json!({ "$udim": [json_num_safe(*s), *o] }),
            XmlPropValue::Ref(_) => return Ok(()),
        };

        let Ok(lua_val) = world::value_from_json(lua, ctx, &json_val) else {
            return Ok(());
        };
        match inst_ud.set(prop, lua_val) {
            Ok(()) => Ok(()),
            Err(mlua::Error::RuntimeError(msg)) if msg.contains("not scriptable") => {
                let _ = world::set_property(lua, ctx, inst_id, prop, json_val);
                Ok(())
            }
            Err(_) => Ok(()),
        }
    }

    struct PendingRef {
        inst_id: String,
        inst_ud: AnyUserData,
        prop: String,
        target_referent: String,
    }

    fn instantiate_item_tree(
        lua: &Lua,
        ctx: &WorldRef,
        item: &ParsedItem,
        parent_id: Option<&str>,
        referent_to_id: &mut HashMap<String, String>,
        pending_refs: &mut Vec<PendingRef>,
    ) -> mlua::Result<Value> {
        let created = match world::create_instance(lua, ctx, &item.class_name, parent_id) {
            Ok(val) => val,
            Err(_) => match world::create_internal_node(
                lua,
                ctx,
                &item.class_name,
                parent_id,
                JsonMap::new(),
            ) {
                Ok(val) => val,
                Err(_) => {
                    let fallback = world::create_instance(lua, ctx, "Folder", parent_id)?;
                    if let Some(fid) = world::instance_id(&fallback) {
                        world::set_property(
                            lua,
                            ctx,
                            &fid,
                            "Name",
                            Json::String(item.class_name.clone()),
                        )?;
                    }
                    fallback
                }
            },
        };

        let inst_id = world::instance_id(&created)
            .ok_or_else(|| err("failed to allocate Instance handle"))?;
        let Value::UserData(inst_ud) = &created else {
            return Err(err("expected Instance userdata"));
        };
        let actual_class = ctx
            .borrow()
            .nodes
            .class_name(&inst_id)
            .unwrap_or(item.class_name.as_str())
            .to_owned();

        if let Some(referent) = &item.referent {
            referent_to_id.insert(referent.clone(), inst_id.clone());
        }

        let mut ordered_indices: Vec<usize> = (0..item.properties.len()).collect();
        ordered_indices.sort_by_key(|&i| prop_priority(&item.properties[i].0));

        for idx in ordered_indices {
            let (prop_name, prop_val) = &item.properties[idx];
            // A file with both a legacy alias ("size") and the real name
            // ("Size") keeps the real one.
            let canon = canonicalize_loaded_prop(&actual_class, prop_name);
            if canon != prop_name.as_str()
                && item.properties.iter().any(|(other, _)| other.as_str() == canon)
            {
                continue;
            }
            if let XmlPropValue::Ref(target_opt) = prop_val {
                if let Some(target_ref) = target_opt {
                    let canon = canonicalize_loaded_prop(&actual_class, prop_name);
                    if canon != "Parent" && canon != "ClassName" {
                        pending_refs.push(PendingRef {
                            inst_id: inst_id.clone(),
                            inst_ud: inst_ud.clone(),
                            prop: canon.to_owned(),
                            target_referent: target_ref.clone(),
                        });
                    }
                }
            } else {
                apply_scalar_prop(
                    lua,
                    ctx,
                    &inst_id,
                    inst_ud,
                    &actual_class,
                    prop_name,
                    prop_val,
                )?;
            }
        }

        for child in &item.children {
            instantiate_item_tree(lua, ctx, child, Some(&inst_id), referent_to_id, pending_refs)?;
        }

        Ok(created)
    }

    pub(super) fn load_objects_from_xml_bytes(
        lua: &Lua,
        ctx: &WorldRef,
        bytes: &[u8],
    ) -> mlua::Result<Table> {
        let parsed_roots = parse_rbx_xml_document(bytes)?;
        let mut referent_to_id = HashMap::new();
        let mut pending_refs = Vec::new();
        let mut root_values = Vec::with_capacity(parsed_roots.len());

        for root_item in &parsed_roots {
            let val = instantiate_item_tree(
                lua,
                ctx,
                root_item,
                None,
                &mut referent_to_id,
                &mut pending_refs,
            )?;
            root_values.push(val);
        }

        for pref in pending_refs {
            let Some(target_id) = referent_to_id.get(&pref.target_referent) else {
                continue;
            };
            let target_val = world::instance(lua, ctx, target_id)?;
            if matches!(target_val, Value::Nil) {
                continue;
            }
            match pref.inst_ud.set(pref.prop.as_str(), target_val) {
                Ok(()) => {}
                Err(mlua::Error::RuntimeError(msg)) if msg.contains("not scriptable") => {
                    let _ = world::set_property(
                        lua,
                        ctx,
                        &pref.inst_id,
                        &pref.prop,
                        json!({ "$ref": target_id }),
                    );
                }
                Err(_) => {
                    let _ = world::set_property(
                        lua,
                        ctx,
                        &pref.inst_id,
                        &pref.prop,
                        json!({ "$ref": target_id }),
                    );
                }
            }
        }

        let result = lua.create_table_with_capacity(root_values.len(), 0)?;
        for (idx, val) in root_values.into_iter().enumerate() {
            result.raw_set(idx + 1, val)?;
        }
        Ok(result)
    }
}

fn tostring_all(lua: &Lua, args: Variadic<Value>) -> mlua::Result<Vec<u8>> {
    let stringify: Function = lua.globals().get("tostring")?;
    let mut out = Vec::new();
    for (index, value) in args.into_iter().enumerate() {
        if index != 0 { out.push(b' '); }
        let text = stringify.call::<mlua::LuaString>(value)?;
        out.extend_from_slice(&text.as_bytes());
    }
    // Roblox (checked): print joins with spaces and drops NUL bytes
    // (print("a\0b") logs "ab").
    out.retain(|&byte| byte != 0);
    Ok(out)
}

fn codec(operation: u32, input: &[u8], parameter: i32) -> mlua::Result<Vec<u8>> {
    let mut output = std::ptr::null_mut();
    let mut output_len = 0usize;
    // `apply` allocates a result only on status 0; return it through the paired
    // release callback so the allocation is not leaked into the VM lifetime.
    let status = unsafe {
        crate::codecs::apply(
            operation,
            input.as_ptr(),
            input.len(),
            &mut output,
            &mut output_len,
            parameter,
        )
    };
    if status != 0 {
        let message = match status {
            2 => "malformed or unsupported codec input",
            3 => "Zstandard library unavailable",
            _ => "codec input exceeds limit",
        };
        return Err(err(message));
    }
    let bytes = unsafe { std::slice::from_raw_parts(output, output_len).to_vec() };
    unsafe {
        crate::codecs::release(output, output_len);
    }
    Ok(bytes)
}

fn push_lz4_length(out: &mut Vec<u8>, mut remaining: usize) {
    while remaining >= 255 {
        out.push(255);
        remaining -= 255;
    }
    out.push(remaining as u8);
}

fn lz4_compress(input: &[u8]) -> mlua::Result<Vec<u8>> {
    const LIMIT: usize = 256 * 1024;
    const MIN_MATCH: usize = 4;
    const LAST_LITERALS: usize = 5;
    const MF_LIMIT: usize = 12;
    const MAX_OFFSET: usize = u16::MAX as usize;
    const HASH_LOG: usize = 14;

    if input.len() > LIMIT {
        return Err(err("LZ4 input exceeds 256 KiB"));
    }
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let emit_final_literals = |out: &mut Vec<u8>, literals: &[u8]| {
        out.push((literals.len().min(15) as u8) << 4);
        if literals.len() >= 15 {
            push_lz4_length(out, literals.len() - 15);
        }
        out.extend_from_slice(literals);
    };
    if input.len() < MF_LIMIT + 1 {
        let mut out = Vec::with_capacity(input.len() + 1);
        emit_final_literals(&mut out, input);
        return Ok(out);
    }

    let hash4 = |at: usize| -> usize {
        let seq = u32::from_le_bytes([input[at], input[at + 1], input[at + 2], input[at + 3]]);
        ((seq.wrapping_mul(2654435761_u32)) >> (32 - HASH_LOG)) as usize
    };

    let mut table = vec![u32::MAX; 1 << HASH_LOG];
    let mut out = Vec::with_capacity(input.len().min(4096) + 16);
    let last_match_start_limit = input.len() - MF_LIMIT;
    let match_end_limit = input.len() - LAST_LITERALS;
    let mut anchor = 0usize;
    let mut pos = 0usize;

    while pos <= last_match_start_limit {
        let h = hash4(pos);
        let candidate = table[h];
        table[h] = pos as u32;

        if candidate != u32::MAX {
            let mut cand = candidate as usize;
            let offset = pos - cand;
            if offset > 0
                && offset <= MAX_OFFSET
                && input[cand..cand + MIN_MATCH] == input[pos..pos + MIN_MATCH]
            {
                while pos > anchor && cand > 0 && input[pos - 1] == input[cand - 1] {
                    pos -= 1;
                    cand -= 1;
                }
                let max_len = match_end_limit - pos;
                let mut match_len = MIN_MATCH;
                while match_len < max_len && input[cand + match_len] == input[pos + match_len] {
                    match_len += 1;
                }

                let lit_len = pos - anchor;
                let match_extra = match_len - MIN_MATCH;
                out.push(((lit_len.min(15) as u8) << 4) | (match_extra.min(15) as u8));
                if lit_len >= 15 {
                    push_lz4_length(&mut out, lit_len - 15);
                }
                out.extend_from_slice(&input[anchor..pos]);
                out.extend_from_slice(&(offset as u16).to_le_bytes());
                if match_extra >= 15 {
                    push_lz4_length(&mut out, match_extra - 15);
                }

                pos += match_len;
                anchor = pos;
                if pos >= 2 && pos - 2 <= last_match_start_limit {
                    table[hash4(pos - 2)] = (pos - 2) as u32;
                }
                continue;
            }
        }
        pos += 1;
    }

    emit_final_literals(&mut out, &input[anchor..]);
    Ok(out)
}

fn lz4_decompress(input: &[u8]) -> mlua::Result<Vec<u8>> {
    const LIMIT: usize = 256 * 1024;
    if input.len() > LIMIT + LIMIT / 255 + 32 {
        return Err(err("LZ4 input exceeds limit"));
    }
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let mut cursor = 0usize;
    let mut output = Vec::new();
    let mut last_match_start = 0usize;
    let mut saw_match = false;
    loop {
        if cursor >= input.len() {
            return Err(err("LZ4 block is missing its final literal sequence"));
        }
        let token = input[cursor];
        cursor += 1;
        let read_length = |cursor: &mut usize, base: usize| -> mlua::Result<usize> {
            let mut length = base;
            if base == 15 {
                loop {
                    let extension = *input
                        .get(*cursor)
                        .ok_or_else(|| err("truncated LZ4 length"))?
                        as usize;
                    *cursor += 1;
                    length = length
                        .checked_add(extension)
                        .filter(|n| *n <= LIMIT)
                        .ok_or_else(|| err("LZ4 output exceeds 256 KiB"))?;
                    if extension != 255 {
                        break;
                    }
                }
            }
            Ok(length)
        };
        let literal_length = read_length(&mut cursor, (token >> 4) as usize)?;
        if literal_length > input.len().saturating_sub(cursor)
            || literal_length > LIMIT - output.len()
        {
            return Err(err("truncated or oversized LZ4 literals"));
        }
        output.extend_from_slice(&input[cursor..cursor + literal_length]);
        cursor += literal_length;
        if cursor == input.len() {
            if saw_match && (literal_length < 5 || output.len() - last_match_start < 12) {
                return Err(err("LZ4 block violates terminal literal constraints"));
            }
            return Ok(output);
        }
        if input.len() - cursor < 2 {
            return Err(err("truncated LZ4 match offset"));
        }
        let offset = usize::from(input[cursor]) | (usize::from(input[cursor + 1]) << 8);
        cursor += 2;
        if offset == 0 || offset > output.len() {
            return Err(err("invalid LZ4 match offset"));
        }
        saw_match = true;
        last_match_start = output.len();
        let match_length = read_length(&mut cursor, (token & 0x0f) as usize)?
            .checked_add(4)
            .filter(|n| *n <= LIMIT)
            .ok_or_else(|| err("LZ4 output exceeds 256 KiB"))?;
        if match_length > LIMIT - output.len() {
            return Err(err("LZ4 output exceeds 256 KiB"));
        }
        for _ in 0..match_length {
            let byte = output[output.len() - offset];
            output.push(byte);
        }
    }
}

/// Luau's luaO_chunkid: how a chunk name appears in messages.
fn chunk_id(name: &str) -> String {
    const IDSIZE: usize = 256;
    let bytes = name.as_bytes();
    match bytes.first() {
        Some(b'=') if bytes.len() <= IDSIZE => name[1..].to_owned(),
        Some(b'=') => String::from_utf8_lossy(&bytes[1..IDSIZE]).into_owned(),
        Some(b'@') if bytes.len() <= IDSIZE => name[1..].to_owned(),
        Some(b'@') => format!("...{}", String::from_utf8_lossy(&bytes[bytes.len() - (IDSIZE - 4)..])),
        _ => {
            let line = bytes.iter().position(|b| *b == b'\n' || *b == b'\r').unwrap_or(bytes.len());
            let len = line.min(IDSIZE - "[string \"...\"]".len() - 1);
            if len < bytes.len() {
                format!("[string \"{}...\"]", String::from_utf8_lossy(&bytes[..len]))
            } else {
                format!("[string \"{name}\"]")
            }
        }
    }
}

/// Installs source helpers whose effects are limited to this Lua VM and its
/// local workspace. The `WorldRef` ties installation to the current session.
pub fn install(lua: &Lua, world: &WorldRef) -> mlua::Result<()> {
    let state = Rc::new(RefCell::new(LocalState::default()));
    state.borrow_mut().folders.insert(String::new());
    state.borrow_mut().file_limit = MAX_FILE;
    state.borrow_mut().total_limit = MAX_TOTAL;
    if let Some(root) = workspace_dir_from_env() {
        let mut st = state.borrow_mut();
        st.disk = Some(DiskMirror { root, scanned_at: None, stamps: HashMap::new() });
        sync_disk(&mut st);
    }
    lua.set_app_data(state.clone());

    super::world::register_getter(world, "MessageOut", |lua, world, id| {
        let is_log = world.borrow().nodes.get(id)
            .is_some_and(|node| node.class_name == "LogService" && !node.destroyed);
        if is_log { Ok(Some(super::signals::signal(lua, world, id, "MessageOut")?)) }
        else { Ok(None) }
    });

    let globals = lua.globals();
    let shared = lua.create_table()?;
    // Keep executor globals in their own stable table. Reads and writes fall
    // through to this VM's globals so scripts still share the same session,
    // while `_G` has the correct executor-environment identity.
    let env = lua.create_table()?;
    env.raw_set("_G", env.clone())?;
    let metatable = lua.create_table()?;
    metatable.set("__index", globals.clone())?;
    metatable.set("__newindex", globals.clone())?;
    let next: Function = globals.get("next")?;
    let iter_globals = globals.clone();
    let env_iter = lua.create_function(move |_, _table: Table| {
        Ok((next.clone(), iter_globals.clone(), Value::Nil))
    })?;
    super::closures::mark_executor_closure(lua, &env_iter)?;
    metatable.set("__iter", env_iter)?;
    env.set_metatable(Some(metatable))?;
    globals.set("_G", env.clone())?;
    let set_executor_global = |name: &str, function: Function| -> mlua::Result<()> {
        super::closures::mark_executor_closure(lua, &function)?;
        globals.set(name, function)
    };

    set_executor_global("getgenv", lua.create_function(move |_, ()| Ok(env.clone()))?)?;
    let renv = globals.clone();
    set_executor_global("getrenv", lua.create_function(move |_, ()| Ok(renv.clone()))?)?;
    globals.set("shared", shared)?;

    set_executor_global(
        "loadstring",
        lua.create_function(|lua, (source, name): (mlua::LuaString, Option<String>)| {
            let source = source.as_bytes();
            if source.len() > MAX_SOURCE {
                return Ok(MultiValue::from_vec(vec![
                    Value::Nil,
                    Value::String(
                        lua.create_string("loadstring source exceeds configured input limit")?,
                    ),
                ]));
            }
            let name = name.unwrap_or_else(|| "=(loadstring)".into());
            match super::integrity::load_source_bytes(lua, &name, source.as_ref()) {
                Ok(function) => {
                    if let Some(environment) = super::closures::raw_vm_debug::stack_environment(lua, 0)? {
                        if !function.set_environment(environment)? {
                            return Err(mlua::Error::RuntimeError(
                                "could not inherit the current script environment".into(),
                            ));
                        }
                    }
                    super::closures::mark_executor_closure(lua, &function)?;
                    Ok(MultiValue::from_vec(vec![Value::Function(function)]))
                }
                Err(e) => {
                    // A compile error reads like Luau's own load: chunk id,
                    // then ":line: message" ("MYRIAD:1: Incomplete statement: ...").
                    let message = match e {
                        mlua::Error::SyntaxError { message, .. } => format!("{}:{message}", chunk_id(&name)),
                        e => e.to_string(),
                    };
                    Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string(message)?)]))
                }
            }
        })?,
    )?;

    for (name, level) in [("print", "info"), ("warn", "warn")] {
        let state = state.clone();
        let world = Rc::downgrade(world);
        globals.set(
            name,
            lua.create_function(move |lua, args: Variadic<Value>| {
                let text = tostring_all(lua, args)?;
                let mut state = state.borrow_mut();
                if state.console.len() >= 4096 {
                    return Err(err("console event limit exceeded"));
                }
                // Luau strings can contain arbitrary bytes. Only the text UI
                // needs UTF-8; MessageOut must retain the original bytes.
                state.console.push((level.to_owned(), String::from_utf8_lossy(&text).into_owned()));
                drop(state);
                if let Some(world) = world.upgrade() { message_out(lua, &world, &text, level == "warn")?; }
                Ok(())
            })?,
        )?;
    }

    let identity_console = state.clone();
    let identity_world = Rc::downgrade(world);
    set_executor_global(
        "printidentity",
        lua.create_function(move |lua, prefix: Option<String>| {
            let text = format!(
                "{} {}",
                prefix.unwrap_or_else(|| "Current identity is".to_owned()),
                super::scheduler::thread_identity(lua)
            );
            let mut state = identity_console.borrow_mut();
            if state.console.len() >= 4096 {
                return Err(err("console event limit exceeded"));
            }
            state.console.push(("info".to_owned(), text.clone()));
            drop(state);
            if let Some(world) = identity_world.upgrade() { message_out(lua, &world, text.as_bytes(), false)?; }
            Ok(())
        })?,
    )?;

    // Output is queued locally. A UI can drain this queue through `takeconsole`.
    let state_console = state.clone();
    set_executor_global(
        "takeconsole",
        lua.create_function(move |lua, ()| {
            let entries = std::mem::take(&mut state_console.borrow_mut().console);
            let t = lua.create_table_with_capacity(entries.len(), 0)?;
            for (i, (level, text)) in entries.into_iter().enumerate() {
                let e = lua.create_table()?;
                e.set("level", level)?;
                e.set("text", text)?;
                t.raw_set(i + 1, e)?;
            }
            Ok(t)
        })?,
    )?;
    let state_clip = state.clone();
    let set_clipboard = lua.create_function(move |_, text: String| {
        if text.len() > MAX_CLIPBOARD {
            return Err(err("clipboard text exceeds 128 KiB"));
        }
        state_clip.borrow_mut().clipboard = Some(text);
        Ok(())
    })?;
    super::closures::mark_executor_closure(lua, &set_clipboard)?;
    for name in ["setclipboard", "toclipboard", "setrbxclipboard"] {
        globals.set(name, set_clipboard.clone())?;
    }
    let state_clip = state.clone();
    set_executor_global(
        "getclipboard",
        lua.create_function(move |lua, ()| match state_clip.borrow().clipboard.clone() {
            Some(s) => Ok(Value::String(lua.create_string(s)?)),
            None => Ok(Value::Nil),
        })?,
    )?;

    // Filesystem is intentionally an in-memory VM workspace (same boundary as
    // the existing local-workspace compatibility layer), never arbitrary disk.
    for (name, state) in [("isfile", state.clone()), ("isfolder", state.clone())] {
        let is_file = name == "isfile";
        set_executor_global(
            name,
            lua.create_function(move |_, path: String| {
                let path = norm_path(&path)?;
                sync_disk(&mut state.borrow_mut());
                let state = state.borrow();
                Ok(if is_file {
                    state.files.contains_key(&path)
                } else {
                    state.folders.contains(&path)
                })
            })?,
        )?;
    }
    let state_mk = state.clone();
    set_executor_global(
        "makefolder",
        lua.create_function(move |_, path: String| {
            let path = norm_path(&path)?;
            let mut state = state_mk.borrow_mut();
            sync_disk(&mut state);
            insert_dirs(&mut state, &path)
        })?,
    )?;
    let state_read = state.clone();
    set_executor_global(
        "readfile",
        lua.create_function(move |lua, path: String| {
            let path = norm_path(&path)?;
            sync_disk(&mut state_read.borrow_mut());
            let bytes = state_read
                .borrow()
                .files
                .get(&path)
                .cloned()
                .ok_or_else(|| err("file does not exist"))?;
            lua.create_string(bytes)
        })?,
    )?;
    let state_chunk = state.clone();
    set_executor_global(
        "readfilechunk",
        lua.create_function(move |lua, (path, offset, length): (String, f64, f64)| {
            if !offset.is_finite()
                || offset.fract() != 0.0
                || offset < 0.0
                || !length.is_finite()
                || length.fract() != 0.0
                || !(0.0..=65536.0).contains(&length)
            {
                return Err(err(
                    "offset must be nonnegative and length must be an integer from 0 to 65536",
                ));
            }
            let path = norm_path(&path)?;
            sync_disk(&mut state_chunk.borrow_mut());
            let state = state_chunk.borrow();
            let bytes = state
                .files
                .get(&path)
                .ok_or_else(|| err("file does not exist"))?;
            let start = offset as usize;
            if start > bytes.len() {
                return Err(err("offset is past end of file"));
            }
            let end = start.saturating_add(length as usize).min(bytes.len());
            lua.create_string(&bytes[start..end])
        })?,
    )?;
    let state_info = state.clone();
    set_executor_global(
        "getfileinfo",
        lua.create_function(move |_, path: String| {
            let path = norm_path(&path)?;
            sync_disk(&mut state_info.borrow_mut());
            let state = state_info.borrow();
            let bytes = state
                .files
                .get(&path)
                .ok_or_else(|| err("file does not exist"))?;
            Ok(bytes.len())
        })?,
    )?;
    let state_quota = state.clone();
    set_executor_global(
        "setworkspacequota",
        lua.create_function(move |_, (file_bytes, total_bytes): (f64, f64)| {
            if !file_bytes.is_finite()
                || file_bytes.fract() != 0.0
                || !(128.0 * 1024.0..=100.0 * 1024.0 * 1024.0).contains(&file_bytes)
            {
                return Err(err(
                    "per-file quota must be an integer from 131072 to 104857600",
                ));
            }
            if !total_bytes.is_finite()
                || total_bytes.fract() != 0.0
                || !(1024.0 * 1024.0..=256.0 * 1024.0 * 1024.0).contains(&total_bytes)
            {
                return Err(err(
                    "total quota must be an integer from 1048576 to 268435456",
                ));
            }
            let mut state = state_quota.borrow_mut();
            let largest = state.files.values().map(Vec::len).max().unwrap_or(0);
            let used: usize = state.files.values().map(Vec::len).sum();
            if (file_bytes as usize) < largest {
                return Err(err("per-file quota is below current workspace usage"));
            }
            if (total_bytes as usize) < used {
                return Err(err("total quota is below current workspace usage"));
            }
            state.file_limit = file_bytes as usize;
            state.total_limit = total_bytes as usize;
            Ok((state.file_limit, state.total_limit))
        })?,
    )?;
    let state_write = state.clone();
    set_executor_global(
        "writefile",
        lua.create_function(move |_, (path, data): (String, mlua::LuaString)| {
            let mut state = state_write.borrow_mut();
            store_workspace_file(&mut state, &path, data.as_bytes().to_vec())?;
            Ok(())
        })?,
    )?;
    let state_append = state.clone();
    set_executor_global(
        "appendfile",
        lua.create_function(move |_, (path, data): (String, mlua::LuaString)| {
            append_workspace_file(&mut state_append.borrow_mut(), &path, data.as_bytes().as_ref())
        })?,
    )?;
    let state_list = state.clone();
    set_executor_global(
        "listfiles",
        lua.create_function(move |lua, path: String| {
            let path = norm_path(&path)?;
            sync_disk(&mut state_list.borrow_mut());
            let state = state_list.borrow();
            if !state.folders.contains(&path) {
                return Err(err("folder does not exist"));
            }
            let mut names: Vec<String> = state
                .files
                .keys()
                .chain(state.folders.iter())
                .filter(|p| !p.is_empty() && parent(p) == path)
                .cloned()
                .collect();
            names.sort();
            let out = lua.create_table_with_capacity(names.len(), 0)?;
            for (i, item) in names.into_iter().enumerate() {
                out.raw_set(i + 1, item)?;
            }
            Ok(out)
        })?,
    )?;
    let state_delete = state.clone();
    set_executor_global(
        "delfile",
        lua.create_function(move |_, path: String| {
            let path = norm_path(&path)?;
            let mut state = state_delete.borrow_mut();
            sync_disk(&mut state);
            state
                .files
                .remove(&path)
                .ok_or_else(|| err("file does not exist"))?;
            disk_remove(&mut state, &path, false);
            Ok(())
        })?,
    )?;
    let state_delete = state.clone();
    set_executor_global(
        "delfolder",
        lua.create_function(move |_, path: String| {
            let path = norm_path(&path)?;
            if path.is_empty() {
                return Err(err("cannot delete workspace root"));
            }
            let prefix = format!("{path}/");
            let mut state = state_delete.borrow_mut();
            sync_disk(&mut state);
            if !state.folders.contains(&path) {
                return Err(err("folder does not exist"));
            }
            state.files.retain(|p, _| !p.starts_with(&prefix));
            state
                .folders
                .retain(|p| p != &path && !p.starts_with(&prefix));
            disk_remove(&mut state, &path, true);
            Ok(())
        })?,
    )?;
    set_executor_global(
        "loadfile",
        lua.create_function(|lua, path: String| {
            let read: Function = lua.globals().get("readfile")?;
            let source: mlua::LuaString = read.call(path.clone())?;
            let load: Function = lua.globals().get("loadstring")?;
            let pair: MultiValue = load.call((source, format!("@{path}")))?;
            Ok(pair)
        })?,
    )?;
    set_executor_global(
        "dofile",
        lua.create_function(|lua, (path, args): (String, Variadic<Value>)| {
            let loadfile: Function = lua.globals().get("loadfile")?;
            let result: MultiValue = loadfile.call(path)?;
            let function = result.into_iter().next().unwrap_or(Value::Nil);
            let Value::Function(function) = function else {
                return Err(err("could not compile workspace file"));
            };
            function.call::<MultiValue>(args)
        })?,
    )?;
    let asset_state = state.clone();
    set_executor_global(
        "getcustomasset",
        lua.create_function(move |_, path: String| {
            let path = norm_path(&path)?;
            let mut state = asset_state.borrow_mut();
            sync_disk(&mut state);
            if !state.files.contains_key(&path) {
                return Err(err("asset file does not exist"));
            }
            let uri = workspace_uri(&path);
            state.assets.insert(uri.clone(), path);
            Ok(uri)
        })?,
    )?;
    set_executor_global(
        "getcustomassetdata",
        lua.create_function(|lua, uri: String| {
            let bytes =
                resolve_workspace_asset(lua, &uri).ok_or_else(|| err("unknown workspace asset"))?;
            lua.create_string(bytes)
        })?,
    )?;

    // JSON uses the same bounded codec registry as world values. Helpers are
    // useful independent of HttpService being present in the projected world.
    set_executor_global(
        "jsonencode",
        lua.create_function(|lua, value: Value| {
            let json = super::values::json_encode_value(lua, &value)?;
            serde_json::to_string(&json).map_err(|e| err(e.to_string()))
        })?,
    )?;
    set_executor_global(
        "jsondecode",
        lua.create_function(|lua, text: String| {
            let json: Json =
                serde_json::from_str(&text).map_err(|e| err(format!("invalid JSON: {e}")))?;
            super::values::from_json(lua, &json)
        })?,
    )?;

    // Reuse the crate's established bounded codec implementation; each call
    // copies its result out of the codec's owned allocation before returning.
    for (name, op) in [
        ("base64encode", 0u32),
        ("base64decode", 1u32),
        ("zstddecompress", 3u32),
    ] {
        set_executor_global(
            name,
            lua.create_function(move |lua, input: mlua::LuaString| {
                lua.create_string(codec(op, input.as_bytes().as_ref(), 0)?)
            })?,
        )?;
    }
    // zstdcompress(data, level?): the level is Zstandard's own, -7 to 22; without one the
    // library's default is used.
    set_executor_global(
        "zstdcompress",
        lua.create_function(|lua, (input, level): (mlua::LuaString, Option<f64>)| {
            let level = match level {
                None => 0,
                Some(level) if level.is_finite() && (-7.0..=22.0).contains(&level) => level as i32,
                Some(_) => return Err(err("zstdcompress level must be from -7 to 22")),
            };
            lua.create_string(codec(2, input.as_bytes().as_ref(), level)?)
        })?,
    )?;
    set_executor_global(
        "lz4compress",
        lua.create_function(|lua, input: mlua::LuaString| {
            lua.create_string(lz4_compress(input.as_bytes().as_ref())?)
        })?,
    )?;
    set_executor_global(
        "lz4decompress",
        lua.create_function(|lua, (input, expected): (mlua::LuaString, Option<usize>)| {
            let output = lz4_decompress(input.as_bytes().as_ref())?;
            if let Some(expected) = expected {
                if expected > 256 * 1024 || expected != output.len() {
                    return Err(err("malformed LZ4 data or incorrect decompressed size"));
                }
            }
            lua.create_string(output)
        })?,
    )?;
    let encode: Function = globals.get("base64encode")?;
    let decode: Function = globals.get("base64decode")?;
    source_crypto::install(lua, &globals, encode, decode)?;
    if let Ok(crypt) = globals.get::<Table>("crypt") {
        for name in ["hash", "hmac", "generatebytes", "generatekey", "encrypt", "decrypt"] {
            if let Ok(func) = crypt.get::<Function>(name) {
                super::closures::mark_executor_closure(lua, &func)?;
            }
        }
    }

    // The legacy compatibility layer exposes one aliased filesystem table.
    let fs = lua.create_table()?;
    for name in [
        "dofile",
        "isfile",
        "isfolder",
        "makefolder",
        "readfile",
        "readfilechunk",
        "getfileinfo",
        "setworkspacequota",
        "writefile",
        "appendfile",
        "listfiles",
        "delfile",
        "delfolder",
        "loadfile",
    ] {
        fs.set(name, globals.get::<Value>(name)?)?;
    }
    globals.set("fs", fs.clone())?;
    globals.set("filesystem", fs)?;

    // Bounded per-VM FastFlag store (`getfflag` / `setfflag`) and headless `messagebox`.
    let state_get_fflag = state.clone();
    set_executor_global(
        "getfflag",
        lua.create_function(move |lua, name: String| {
            let key = normalize_fflag_key(&name)?;
            let entry = state_get_fflag.borrow().fflags.get(&key).cloned();
            match entry {
                None => Ok(Value::Nil),
                Some(FFlagValue::Bool(b)) => Ok(Value::Boolean(b)),
                Some(FFlagValue::Int(i)) => Ok(Value::Integer(i)),
                Some(FFlagValue::Number(n)) => Ok(Value::Number(n)),
                Some(FFlagValue::Str(s)) => Ok(Value::String(lua.create_string(&s)?)),
            }
        })?,
    )?;
    let state_set_fflag = state.clone();
    set_executor_global(
        "setfflag",
        lua.create_function(move |_, (name, value): (String, Value)| {
            let key = normalize_fflag_key(&name)?;
            let parsed = match value {
                Value::Boolean(b) => FFlagValue::Bool(b),
                Value::Integer(i) => FFlagValue::Int(i),
                Value::Number(n) if n.is_finite() => {
                    if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
                        FFlagValue::Int(n as i64)
                    } else {
                        FFlagValue::Number(n)
                    }
                }
                Value::Number(_) => return Err(err("FFlag numeric value must be finite")),
                Value::String(s) => {
                    let text = s.to_str()?.to_owned();
                    if text.len() > MAX_FFLAG_VALUE {
                        return Err(err("FFlag string value exceeds 4096 bytes"));
                    }
                    FFlagValue::Str(text)
                }
                _ => return Err(err("FFlag value must be a string, boolean, or number")),
            };
            let mut st = state_set_fflag.borrow_mut();
            if !st.fflags.contains_key(&key) && st.fflags.len() >= MAX_FFLAGS {
                return Err(err("FFlag limit exceeded (512)"));
            }
            st.fflags.insert(key, parsed);
            Ok(true)
        })?,
    )?;

    let state_msgbox = state.clone();
    set_executor_global(
        "messagebox",
        lua.create_function(
            move |_, (text, caption, flags): (Value, Option<Value>, Option<Value>)| {
                let Value::String(text_s) = text else {
                    return Err(err("messagebox text must be a string"));
                };
                let text_str = text_s.to_str()?;
                if text_str.len() > MAX_MESSAGEBOX_TEXT {
                    return Err(err("messagebox text exceeds 16 KiB"));
                }
                let caption_str = match caption {
                    None | Some(Value::Nil) => None,
                    Some(Value::String(s)) => {
                        let c = s.to_str()?;
                        if c.len() > MAX_MESSAGEBOX_CAPTION {
                            return Err(err("messagebox caption exceeds 1 KiB"));
                        }
                        (!c.is_empty()).then(|| c.to_owned())
                    }
                    Some(_) => return Err(err("messagebox caption must be a string")),
                };
                match flags {
                    None | Some(Value::Nil) | Some(Value::Integer(_)) => {}
                    Some(Value::Number(n)) if n.is_finite() && n.fract() == 0.0 => {}
                    Some(_) => return Err(err("messagebox flags must be an integer")),
                }
                let formatted = match caption_str {
                    Some(cap) => format!("[{cap}] {text_str}"),
                    None => text_str.to_owned(),
                };
                let mut st = state_msgbox.borrow_mut();
                if st.console.len() >= 4096 {
                    return Err(err("console event limit exceeded"));
                }
                st.console.push(("info".to_owned(), formatted));
                Ok(1i64)
            },
        )?,
    )?;

    // File dialogs. A headless client has no one to pick a file, so every dialog is
    // cancelled at once: nil, as when the user closes it.
    for name in ["openfiledialog", "openfilesdialog", "openfolderdialog", "savefiledialog"] {
        set_executor_global(
            name,
            lua.create_function(move |_, args: MultiValue| {
                // savefiledialog(content, options); the others take only options.
                let options = if name == "savefiledialog" { args.get(1) } else { args.front() };
                match options {
                    None | Some(Value::Nil | Value::Table(_)) => Ok(Value::Nil),
                    Some(_) => Err(err(&format!("{name} options must be a table"))),
                }
            })?,
        )?;
    }

    // `saveinstance` / `saveplace` (.rbxlx / .rbxmx XML serializer) & `GetObjects`.
    let save_collect_world = Rc::downgrade(world);
    let collect_scripts_fn = lua.create_function(
        move |lua, (arg1, arg2): (Option<Value>, Option<Value>)| {
            let ctx = save_collect_world
                .upgrade()
                .ok_or_else(|| err("world has been released"))?;
            rbx_xml::collect_scripts_needing_decompile(lua, &ctx, arg1, arg2)
        },
    )?;
    super::closures::mark_executor_closure(lua, &collect_scripts_fn)?;

    let save_exec_world = Rc::downgrade(world);
    let save_exec_state = state.clone();
    let finish_save_fn = lua.create_function(
        move |lua, (arg1, arg2, decompiled_val): (Option<Value>, Option<Value>, Option<Table>)| {
            let ctx = save_exec_world
                .upgrade()
                .ok_or_else(|| err("world has been released"))?;
            let (target_id, opts) = rbx_xml::parse_save_call(&ctx, arg1, arg2)?;
            let normalized_path = norm_path(&opts.file_path)?;
            if normalized_path.is_empty() {
                return Err(err("saveinstance file path is empty"));
            }
            let mut decompiled = HashMap::new();
            if let Some(tbl) = decompiled_val {
                for pair in tbl.pairs::<String, String>() {
                    let (k, v) = pair?;
                    if v.len() <= rbx_xml::MAX_XML_BYTES {
                        decompiled.insert(k, v);
                    }
                }
            }
            let (xml, reduced) = {
                let world_ref = ctx.borrow();
                rbx_xml::serialize_hierarchy(&world_ref, &target_id, &opts, &decompiled)?
            };
            let mut st = save_exec_state.borrow_mut();
            if reduced && st.console.len() < 4096 {
                st.console.push((
                    "warn".to_owned(),
                    "saveinstance: the full save is over 96 MiB, so mesh, union and collision data was left out. Save part of the place (for example saveinstance(workspace.Map)) to keep it.".to_owned(),
                ));
            }
            if opts.return_string {
                store_workspace_file(&mut st, &normalized_path, xml.as_bytes().to_vec())?;
                lua.create_string(&xml)
            } else {
                let saved_path = store_workspace_file(&mut st, &normalized_path, xml.into_bytes())?;
                lua.create_string(&saved_path)
            }
        },
    )?;
    super::closures::mark_executor_closure(lua, &finish_save_fn)?;

    let save_wrapper_factory = lua
        .load(
            r#"
            local collectScripts, finishSave = ...
            return function(arg1, arg2)
                local decompiled = nil
                local wantDecompile = (type(arg1) == "table" and arg1.Decompile == true and arg2 == nil)
                    or (type(arg2) == "table" and arg2.Decompile == true)
                if wantDecompile and type(decompile) == "function" then
                    local pending = collectScripts(arg1, arg2)
                    if pending ~= nil then
                        decompiled = {}
                        for _, item in ipairs(pending) do
                            local ok, src = pcall(decompile, item.instance)
                            if ok and type(src) == "string" then
                                decompiled[item.id] = src
                            end
                        end
                    end
                end
                return finishSave(arg1, arg2, decompiled)
            end
        "#,
        )
        .set_name("=saveinstance")
        .into_function()?;
    super::closures::mark_executor_closure(lua, &save_wrapper_factory)?;
    let save_fn: Function = save_wrapper_factory.call((collect_scripts_fn, finish_save_fn))?;
    super::closures::mark_executor_closure(lua, &save_fn)?;
    // `saveinstance` runs UniversalSynSaveInstance, the save script most executors use: it
    // decompiles scripts, saves binary files and covers more of the place. It is bundled
    // unmodified with its licence and credit (vendor/universal-syn-save-instance), so a save
    // needs no download.
    // Rove's own writer stays as `saveinstance(..., { Native = true })`, for `ReturnString`,
    // and as the fallback whenever the script cannot run.
    let synsave_factory: Function = lua
        .load(SYNSAVEINSTANCE_LOADER)
        .set_name("=saveinstance")
        .into_function()?;
    super::closures::mark_executor_closure(lua, &synsave_factory)?;
    let source_text = lua.create_function(|lua, ()| lua.create_string(SYNSAVEINSTANCE_SOURCE))?;
    let helper_texts = lua.create_function(|lua, ()| {
        let helpers = lua.create_table()?;
        for (name, text) in SYNSAVEINSTANCE_HELPERS {
            helpers.set(name, text)?;
        }
        Ok(helpers)
    })?;
    let cache_read = lua.create_function(|lua, (kind, version): (String, String)| {
        let Some(path) = ussi_cache_path(&kind, &version) else {
            return Ok(None);
        };
        let Ok(file) = std::fs::File::open(&path) else {
            return Ok(None);
        };
        if file.metadata().map_or(true, |meta| meta.len() > USSI_CACHE_LIMIT) {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        if std::io::Read::read_to_end(&mut std::io::Read::take(file, USSI_CACHE_LIMIT), &mut bytes).is_err() {
            return Ok(None);
        }
        Ok(Some(lua.create_string(bytes)?))
    })?;
    let cache_write = lua.create_function(|_, (kind, version, text): (String, String, mlua::String)| {
        let Some(path) = ussi_cache_path(&kind, &version) else {
            return Ok(());
        };
        let bytes = text.as_bytes();
        // The dump for a version never changes; the probe results may grow.
        if bytes.len() as u64 > USSI_CACHE_LIMIT || (kind == "API_DUMP" && path.exists()) {
            return Ok(());
        }
        let Some(dir) = path.parent() else { return Ok(()) };
        if std::fs::create_dir_all(dir).is_err() {
            return Ok(());
        }
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::write(&temp, &bytes[..]).is_ok() && std::fs::rename(&temp, &path).is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        Ok(())
    })?;
    super::closures::mark_executor_closure(lua, &source_text)?;
    super::closures::mark_executor_closure(lua, &helper_texts)?;
    super::closures::mark_executor_closure(lua, &cache_read)?;
    super::closures::mark_executor_closure(lua, &cache_write)?;
    let synsave: Function = synsave_factory.call((source_text, helper_texts, cache_read, cache_write))?;
    let synsave = super::closures::wrap_executor_builtin(lua, synsave, "synsaveinstance")?;
    let routed_factory: Function = lua
        .load(
            r#"
            local native, synsave = ...
            return function(...)
                local args = table.pack(...)
                local options
                for i = 1, args.n do
                    if type(args[i]) == "table" and typeof(args[i][1]) ~= "Instance" then options = args[i] end
                end
                if options and (options.Native == true or options.ReturnString == true) then
                    return native(...)
                end
                -- The save decompiles scripts one at a time; start them all now on background
                -- threads so each request finds its source ready. Only the scripts it saves:
                -- the instances passed in (alone or in a list) and their descendants, or the
                -- whole game when none or the game itself is passed.
                local skipScripts = options and (options.noscripts == true or options.NoScripts == true)
                if not skipScripts and type(__rove_decompile_prefetch) == "function" then
                    pcall(function()
                        local roots = {}
                        for i = 1, args.n do
                            local value = args[i]
                            if typeof(value) == "Instance" then
                                table.insert(roots, value)
                            elseif type(value) == "table" and value ~= options then
                                for _, item in value do
                                    if typeof(item) == "Instance" then table.insert(roots, item) end
                                end
                            end
                        end
                        local whole = #roots == 0
                        for _, root in roots do
                            if root == game then whole = true end
                        end
                        if whole then roots = { game } end
                        local scripts = {}
                        local function consider(item)
                            if item:IsA("LocalScript") or item:IsA("ModuleScript")
                                or (item:IsA("Script") and item.RunContext == Enum.RunContext.Client) then
                                table.insert(scripts, item)
                            end
                        end
                        for _, root in roots do
                            if root ~= game then consider(root) end
                            for _, item in root:GetDescendants() do consider(item) end
                        end
                        if #scripts > 0 then __rove_decompile_prefetch(scripts) end
                    end)
                end
                -- Rove's decompile and getscriptbytecode stop on their own (10 s), so the save
                -- script's per-call timeout workers only add a frame or more per script. Turn
                -- them off unless the caller chose a timeout (option names are case-insensitive).
                local function named(t, names)
                    for key in t do
                        if type(key) == "string" and names[string.lower(key)] then return true end
                    end
                    return false
                end
                local extra = {}
                if not (options and named(options, { decompiletimeout = true, decompilertimeout = true, timeout = true })) then
                    extra.DecompileTimeout = -1
                end
                if not (options and named(options, { bytecodetimeout = true })) then
                    extra.BytecodeTimeout = -1
                end
                if next(extra) then
                    if options then
                        local copy = table.clone(options)
                        for key, value in extra do copy[key] = value end
                        for i = 1, args.n do
                            if args[i] == options then args[i] = copy end
                        end
                    else
                        args.n += 1
                        args[args.n] = extra
                    end
                end
                -- A live game keeps changing while a save runs, so one failed attempt is
                -- retried before Rove's own writer takes over.
                local ok, result = pcall(synsave, table.unpack(args, 1, args.n))
                if ok then
                    return result
                end
                local first = result
                if not string.find(tostring(first), "did not compile", 1, true) then
                    ok, result = pcall(synsave, table.unpack(args, 1, args.n))
                    if ok then
                        return result
                    end
                end
                warn("saveinstance: UniversalSynSaveInstance failed (" .. tostring(result) .. "); saving with Rove's built-in writer instead")
                return native(...)
            end
        "#,
        )
        .set_name("=saveinstance")
        .into_function()?;
    super::closures::mark_executor_closure(lua, &routed_factory)?;
    let routed: Function = routed_factory.call((save_fn.clone(), synsave.clone()))?;
    let routed = super::closures::wrap_executor_builtin(lua, routed, "saveinstance")?;
    globals.set("saveinstance", routed.clone())?;
    globals.set("saveplace", routed)?;
    globals.set("synsaveinstance", synsave)?;

    let get_obj_world = Rc::downgrade(world);
    let get_obj_state = state.clone();
    let get_objects_global = lua.create_function(move |lua, uri: Value| {
        let Value::String(uri_s) = uri else {
            return Err(err("GetObjects asset URI must be a string"));
        };
        let uri_str = uri_s.to_str()?;
        let ctx = get_obj_world
            .upgrade()
            .ok_or_else(|| err("world has been released"))?;
        let bytes = read_workspace_model_bytes(lua, &get_obj_state, &uri_str)?;
        rbx_xml::load_objects_from_xml_bytes(lua, &ctx, &bytes)
    })?;
    set_executor_global("GetObjects", get_objects_global)?;

    let dm_obj_world = Rc::downgrade(world);
    let dm_obj_state = state.clone();
    let dm_get_objects = lua.create_function(move |lua, (receiver, uri): (Value, Value)| {
        let ctx = dm_obj_world
            .upgrade()
            .ok_or_else(|| err("world has been released"))?;
        if !super::world::instance_belongs_to(&receiver, &ctx)
            || super::world::instance_id(&receiver)
                .is_none_or(|id| !super::world::is_a(&ctx, &id, "DataModel"))
        {
            return Err(err("GetObjects requires DataModel"));
        }
        let Value::String(uri_s) = uri else {
            return Err(err("GetObjects asset URI must be a string"));
        };
        let uri_str = uri_s.to_str()?;
        let bytes = read_workspace_model_bytes(lua, &dm_obj_state, &uri_str)?;
        rbx_xml::load_objects_from_xml_bytes(lua, &ctx, &bytes)
    })?;
    super::closures::mark_executor_closure(lua, &dm_get_objects)?;
    state.borrow_mut().game_get_objects = Some(lua.create_registry_value(dm_get_objects)?);
    super::world::register_keyed_getter(world, "GetObjects", game_get_objects_getter);

    Ok(())
}

/// Give each authored source job the Luau sandbox-thread style environment:
/// ordinary writes live in this overlay, while reads can see executor globals.
pub(super) fn executor_job_environment(lua: &Lua) -> mlua::Result<Table> {
    let environment = lua.create_table()?;
    let metatable = lua.create_table()?;
    // Globals the executor shares with the engine are read from the engine
    // table (getrenv()), so assigning getrenv().warn changes warn here too.
    let engine = lua.named_registry_value::<Option<Table>>("rove.engine_globals")?;
    let shared = lua.named_registry_value::<Option<Table>>("rove.engine_shared")?;
    match (engine, shared) {
        (Some(engine), Some(shared)) => {
            let index: Function = unsafe {
                lua.exec_raw((lua.globals(), engine, shared), |state| {
                    unsafe extern "C-unwind" {
                        fn rove_vm_make_executor_env_index(state: *mut mlua::ffi::lua_State);
                    }
                    rove_vm_make_executor_env_index(state);
                })?
            };
            metatable.set("__index", index)?;
        }
        _ => metatable.set("__index", lua.globals())?,
    }
    environment.set_metatable(Some(metatable))?;
    // Safe like a Roblox script environment until getfenv/setfenv: builtins
    // are fastcalls and pcall is a fast protected call.
    super::closures::raw_vm_debug::mark_environment_safe(lua, environment.clone())?;
    Ok(environment)
}

pub(super) fn set_thread_environment(
    lua: &Lua,
    thread: &mlua::Thread,
    environment: Table,
) -> mlua::Result<()> {
    unsafe {
        lua.exec_raw::<bool>((thread, environment), |state| {
            let environment_slot = mlua::ffi::lua_gettop(state);
            let thread_slot = environment_slot - 1;
            mlua::ffi::lua_pushvalue(state, environment_slot);
            let changed = mlua::ffi::lua_setfenv(state, thread_slot) != 0;
            mlua::ffi::lua_settop(state, thread_slot - 1);
            mlua::ffi::lua_pushboolean(state, i32::from(changed));
        })
        .and_then(|changed| {
            if changed {
                Ok(())
            } else {
                Err(mlua::Error::RuntimeError(
                    "could not set authored thread environment".into(),
                ))
            }
        })
    }
}

#[cfg(test)]
#[path = "source_helpers_tests.rs"]
mod tests;
