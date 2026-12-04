//! Local, fixture-backed service bindings for the Rust Luau host.
//!
//! These adapters expose values already present in the current World. They do
//! not make Roblox requests or manufacture server/session telemetry.

use super::{
    values,
    world::{self, WorldRef},
};
use mlua::{
    Lua, MetaMethod, MultiValue, ObjectLike, UserData, UserDataFields, UserDataMethods, Value,
    Vector,
};
use serde_json::{json, Value as Json};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    rc::{Rc, Weak},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_URL_BYTES: usize = 1024 * 1024;
const MAX_TEST_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_DEBRIS_ITEMS: usize = 1000;
const MAX_CORE_KEY_BYTES: usize = 256;
const MAX_NOTIFICATION_TITLE_BYTES: usize = 1024;
const MAX_NOTIFICATION_TEXT_BYTES: usize = 4096;
const MAX_LOG_HISTORY_ENTRIES: usize = 512;
const MAX_LOG_HISTORY_BYTES: usize = 128 * 1024;
const MAX_USER_INFO_IDS: usize = 200;
const MAX_CONTEXT_ACTIONS: usize = 256;
const MAX_CONTEXT_INPUT_TYPES: usize = 64;
const MAX_CONTEXT_ACTION_NAME_BYTES: usize = 256;
const MAX_SELECTION_ITEMS: usize = 4096;
const MAX_TELEPORT_SETTINGS: usize = 64;
const MAX_TELEPORT_REQUESTS: usize = 64;
const MAX_TELEPORT_KEY_BYTES: usize = 256;
const MAX_TELEPORT_STRING_BYTES: usize = 4096;
const MAX_TELEPORT_DATA_BYTES: usize = 64 * 1024;
const MAX_TELEPORT_PLAYERS: usize = 200;
const MAX_TELEPORT_OPTIONS_DATA: usize = 256;
const MAX_AWAKE_SCAN_NODES: usize = 50_000;
const MAX_CLOSE_CALLBACKS: usize = 64;
const MAX_MARKETPLACE_OVERRIDES: usize = 1024;
const MAX_COLLISION_GROUPS: usize = 32;
const MAX_COLLISION_GROUP_NAME_BYTES: usize = 100;
const DEFAULT_LIGHTING_MINUTES: f64 = 14.0 * 60.0;
const DEFAULT_GEOGRAPHIC_LATITUDE: f64 = 41.733;
const DEFAULT_MOON_PHASE: f64 = 0.75;
const LOG_LISTENER_OWNER: &str = "__rove_log_service__";
const CAS_INPUT_LISTENER_OWNER: &str = "__rove_cas_input__";

const CORE_GUI_INDIVIDUAL_TYPES: &[&str] = &[
    "PlayerList",
    "Health",
    "Backpack",
    "Chat",
    "EmotesMenu",
    "Captures",
    "SelfView",
];

const CORE_GUI_ALL_KNOWN_TYPES: &[&str] = &[
    "PlayerList",
    "Health",
    "Backpack",
    "Chat",
    "EmotesMenu",
    "Captures",
    "SelfView",
    "AvatarSwitcher",
    "ExperienceShop",
];

struct ScheduledDebris {
    instance_id: String,
    deadline: Instant,
}

type DebrisQueues = Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, VecDeque<ScheduledDebris>)>>>;
type PlayerMouseCache = Rc<RefCell<HashMap<(usize, String), String>>>;

struct RunServiceState {
    rendering_3d_enabled: bool,
    roblox_gui_focused: bool,
    throttle_framerate_enabled: bool,
}

impl Default for RunServiceState {
    fn default() -> Self {
        Self {
            rendering_3d_enabled: true,
            roblox_gui_focused: false,
            throttle_framerate_enabled: false,
        }
    }
}

type RunServiceStates = Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, RunServiceState)>>>;

#[derive(Clone)]
enum ResetCallbackState {
    Enabled(bool),
    Bindable(String),
}

struct StarterGuiState {
    core_gui_enabled: HashMap<String, bool>,
    topbar_enabled: bool,
    dev_console_visible: bool,
    chat_active: bool,
    avatar_context_menu_enabled: bool,
    chat_bar_disabled: bool,
    points_notifications_active: bool,
    badges_notifications_active: bool,
    vr_laser_pointer_mode: i64,
    reset_button_callback: ResetCallbackState,
}

impl Default for StarterGuiState {
    fn default() -> Self {
        let core_gui_enabled = CORE_GUI_ALL_KNOWN_TYPES
            .iter()
            .map(|&name| (name.to_owned(), true))
            .collect();
        Self {
            core_gui_enabled,
            topbar_enabled: true,
            dev_console_visible: false,
            chat_active: false,
            avatar_context_menu_enabled: false,
            chat_bar_disabled: false,
            points_notifications_active: true,
            badges_notifications_active: true,
            vr_laser_pointer_mode: 0,
            reset_button_callback: ResetCallbackState::Enabled(true),
        }
    }
}

type StarterGuiStates = Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, StarterGuiState)>>>;

struct LogEntry {
    message: Vec<u8>,
    message_type: &'static str,
    timestamp: f64,
}

#[derive(Default)]
struct LogServiceState {
    entries: VecDeque<LogEntry>,
    total_bytes: usize,
    skip_owned_deliveries: usize,
    attached_id: Option<String>,
}

type LogServiceStates = Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, LogServiceState)>>>;

struct GuiServiceState {
    menu_is_open: bool,
    preferred_transparency: f64,
    reduced_motion_enabled: bool,
    auto_select_gui_enabled: bool,
    gui_navigation_enabled: bool,
    selected_object: Option<String>,
}

impl Default for GuiServiceState {
    fn default() -> Self {
        Self {
            menu_is_open: false,
            preferred_transparency: 1.0,
            reduced_motion_enabled: false,
            auto_select_gui_enabled: true,
            gui_navigation_enabled: true,
            selected_object: None,
        }
    }
}

type GuiServiceStates = Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, GuiServiceState)>>>;

#[derive(Clone)]
struct ContextInputItem {
    /// "KeyCode", "UserInputType", "PlayerActions", or "string" for a
    /// string hotkey (Roblox accepts one; no device input matches it).
    enum_type: &'static str,
    item_name: String,
}

struct ContextActionEntry {
    callback: mlua::Function,
    create_touch_button: bool,
    priority_level: i32,
    input_types: Vec<ContextInputItem>,
    title: Option<String>,
    description: Option<String>,
    image: Option<String>,
    position: Option<Json>,
    button_id: Option<String>,
    sequence: u64,
}

#[derive(Default)]
struct ContextActionServiceState {
    actions: HashMap<String, ContextActionEntry>,
    next_sequence: u64,
    attached_uis_id: Option<String>,
}

type ContextActionServiceStates =
    Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, ContextActionServiceState)>>>;

#[derive(Default)]
struct SelectionState {
    selected: Vec<String>,
}

type SelectionStates = Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, SelectionState)>>>;
type SelectionWorldRegistry = Rc<RefCell<Vec<Weak<RefCell<world::World>>>>>;
struct SelectionRemoveHookInstalled;

#[derive(Default)]
struct SoundServiceState {
    ambient_reverb: Option<String>,
    distance_factor: Option<f64>,
    doppler_scale: Option<f64>,
    rolloff_scale: Option<f64>,
    respect_filtering_enabled: Option<bool>,
}

type SoundServiceStates =
    Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, SoundServiceState)>>>;

#[derive(Default)]
struct TeleportServiceState {
    settings: HashMap<String, Json>,
    teleport_gui: Option<String>,
    local_teleport_data: Option<Json>,
    options_data: HashMap<String, Json>,
}

type TeleportServiceStates =
    Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, TeleportServiceState)>>>;

struct WorkspaceRuntimeState {
    base_instant: Instant,
    base_epoch_secs: f64,
    last_server_time: f64,
    fps_getter: Option<mlua::Function>,
}

impl WorkspaceRuntimeState {
    fn new(fps_getter: Option<mlua::Function>) -> Self {
        let base_epoch_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        Self {
            base_instant: Instant::now(),
            base_epoch_secs,
            last_server_time: base_epoch_secs,
            fps_getter,
        }
    }
}

type WorkspaceRuntimeStates =
    Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, WorkspaceRuntimeState)>>>;

#[derive(Default)]
struct MarketplaceServiceState {
    user_gamepasses: HashMap<(i64, i64), bool>,
    wildcard_gamepasses: HashMap<i64, bool>,
}

type MarketplaceServiceStates =
    Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, MarketplaceServiceState)>>>;

#[derive(Default)]
struct DataModelRuntimeState {
    close_callbacks: Vec<mlua::Function>,
}

type DataModelRuntimeStates =
    Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, DataModelRuntimeState)>>>;

#[derive(Clone)]
struct PhysicsCollisionGroupRow {
    id: u8,
    mask: u32,
    name: String,
}

struct PhysicsServiceState {
    initialized: bool,
    rows: Vec<PhysicsCollisionGroupRow>,
}

impl Default for PhysicsServiceState {
    fn default() -> Self {
        Self {
            initialized: false,
            rows: vec![PhysicsCollisionGroupRow {
                id: 0,
                mask: u32::MAX,
                name: "Default".into(),
            }],
        }
    }
}

type PhysicsServiceStates =
    Rc<RefCell<HashMap<usize, (Weak<RefCell<world::World>>, PhysicsServiceState)>>>;

#[derive(Clone, Copy)]
struct LocalPages {
    class_name: &'static str,
}

impl UserData for LocalPages {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_meta_field("__type", "Instance");
        fields.add_field_method_get("IsFinished", |_, _| Ok(true));
        fields.add_field_method_get("ClassName", |lua, this| lua.create_string(this.class_name));
        fields.add_field_method_get("Name", |lua, this| lua.create_string(this.class_name));
        fields.add_field_method_get("Parent", |_, _| Ok(Value::Nil));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(this.class_name.to_owned())
        });
        methods.add_meta_method_mut(
            MetaMethod::NewIndex,
            |_, _, (key, _): (String, Value)| -> mlua::Result<()> {
                Err(mlua::Error::RuntimeError(format!(
                    "property '{key}' is read-only"
                )))
            },
        );
        methods.add_method("GetCurrentPage", |lua, _, args: MultiValue| {
            if !args.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetCurrentPage takes no arguments".into(),
                ));
            }
            lua.create_table()
        });
        methods.add_method("AdvanceToNextPageAsync", |_, _, args: MultiValue| {
            if !args.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "AdvanceToNextPageAsync takes no arguments".into(),
                ));
            }
            Ok(())
        });
        methods.add_method("IsA", |_, this, class: String| {
            Ok(class == this.class_name
                || class == "Pages"
                || class == "Instance"
                || class == "Object")
        });
    }
}

/// Client calls games make that need only a well-formed answer here (found by
/// the game sweep): friends/places queries give a finished, empty page set,
/// GetFriendsOnline an empty list, voice is off, and bubble chat settings are
/// accepted. (Real friend data would need a signed-in web call.)
fn players_get_friends_async(lua: &Lua, _: &WorldRef, _: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    if args.is_empty() || matches!(args.front(), Some(Value::Nil)) {
        return Err(mlua::Error::RuntimeError("Argument 1 missing or nil".into()));
    }
    Ok(MultiValue::from_vec(vec![Value::UserData(lua.create_userdata(LocalPages { class_name: "FriendPages" })?)]))
}
fn asset_get_game_places_async(lua: &Lua, _: &WorldRef, _: &str, _: MultiValue) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![Value::UserData(lua.create_userdata(LocalPages { class_name: "StandardPages" })?)]))
}
fn player_get_friends_online(lua: &Lua, _: &WorldRef, _: &str, _: MultiValue) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![Value::Table(lua.create_table()?)]))
}
fn chat_set_bubble_chat_settings(_: &Lua, _: &WorldRef, _: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    if !matches!(args.front(), Some(Value::Table(_))) {
        return Err(mlua::Error::RuntimeError("Unable to cast value to Dictionary".into()));
    }
    Ok(MultiValue::new())
}
fn voice_is_enabled_for_user(_: &Lua, _: &WorldRef, _: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    if args.is_empty() || matches!(args.front(), Some(Value::Nil)) {
        return Err(mlua::Error::RuntimeError("Argument 1 missing or nil".into()));
    }
    Ok(MultiValue::from_vec(vec![Value::Boolean(false)]))
}

fn ensure_enums(lua: &Lua) -> mlua::Result<()> {
    if matches!(lua.globals().get::<Value>("Enum")?, Value::Nil) {
        super::enums::install(lua)?;
    }
    Ok(())
}

fn ensure_value_types(lua: &Lua) -> mlua::Result<()> {
    if matches!(lua.globals().get::<Value>("UDim2")?, Value::Nil) {
        super::value_types::install(lua)?;
    }
    Ok(())
}

fn with_run_service_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut RunServiceState) -> R,
) -> R {
    if lua.app_data_ref::<RunServiceStates>().is_none() {
        lua.set_app_data(RunServiceStates::default());
    }
    let states = lua
        .app_data_ref::<RunServiceStates>()
        .expect("RunService state installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, RunServiceState::default()));
    f(state)
}

fn with_starter_gui_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut StarterGuiState) -> R,
) -> R {
    if lua.app_data_ref::<StarterGuiStates>().is_none() {
        lua.set_app_data(StarterGuiStates::default());
    }
    let states = lua
        .app_data_ref::<StarterGuiStates>()
        .expect("StarterGui state installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, StarterGuiState::default()));
    f(state)
}

fn with_log_service_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut LogServiceState) -> R,
) -> R {
    if lua.app_data_ref::<LogServiceStates>().is_none() {
        lua.set_app_data(LogServiceStates::default());
    }
    let states = lua
        .app_data_ref::<LogServiceStates>()
        .expect("LogService state installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, LogServiceState::default()));
    f(state)
}

fn with_gui_service_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut GuiServiceState) -> R,
) -> R {
    if lua.app_data_ref::<GuiServiceStates>().is_none() {
        lua.set_app_data(GuiServiceStates::default());
    }
    let states = lua
        .app_data_ref::<GuiServiceStates>()
        .expect("GuiService state installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, GuiServiceState::default()));
    f(state)
}

fn with_context_action_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut ContextActionServiceState) -> R,
) -> R {
    if lua.app_data_ref::<ContextActionServiceStates>().is_none() {
        lua.set_app_data(ContextActionServiceStates::default());
    }
    let states = lua
        .app_data_ref::<ContextActionServiceStates>()
        .expect("ContextActionService state installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, ContextActionServiceState::default()));
    f(state)
}

fn with_selection_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut SelectionState) -> R,
) -> R {
    if lua.app_data_ref::<SelectionStates>().is_none() {
        lua.set_app_data(SelectionStates::default());
    }
    let states = lua
        .app_data_ref::<SelectionStates>()
        .expect("Selection state installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, SelectionState::default()));
    f(state)
}

fn with_sound_service_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut SoundServiceState) -> R,
) -> R {
    if lua.app_data_ref::<SoundServiceStates>().is_none() {
        lua.set_app_data(SoundServiceStates::default());
    }
    let states = lua
        .app_data_ref::<SoundServiceStates>()
        .expect("SoundService state installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, SoundServiceState::default()));
    f(state)
}

fn with_teleport_service_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut TeleportServiceState) -> R,
) -> R {
    if lua.app_data_ref::<TeleportServiceStates>().is_none() {
        lua.set_app_data(TeleportServiceStates::default());
    }
    let states = lua
        .app_data_ref::<TeleportServiceStates>()
        .expect("TeleportService state installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, TeleportServiceState::default()));
    f(state)
}

fn with_workspace_runtime_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut WorkspaceRuntimeState) -> R,
) -> R {
    if lua.app_data_ref::<WorkspaceRuntimeStates>().is_none() {
        lua.set_app_data(WorkspaceRuntimeStates::default());
    }
    let fps_fallback = lua
        .globals()
        .get::<Option<mlua::Function>>("getfpscap")
        .ok()
        .flatten();
    let states = lua
        .app_data_ref::<WorkspaceRuntimeStates>()
        .expect("WorkspaceRuntimeState installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, WorkspaceRuntimeState::new(fps_fallback.clone())));
    if state.fps_getter.is_none() {
        state.fps_getter = fps_fallback;
    }
    f(state)
}

fn debris_queues(lua: &Lua) -> DebrisQueues {
    if lua.app_data_ref::<DebrisQueues>().is_none() {
        lua.set_app_data(DebrisQueues::default());
    }
    lua.app_data_ref::<DebrisQueues>()
        .expect("debris queue installed")
        .clone()
}

fn world_key(ctx: &WorldRef) -> usize {
    Rc::as_ptr(ctx) as usize
}

/// Pump delayed local Debris destruction from the host's world tick.
pub fn tick(lua: &Lua, ctx: &WorldRef) -> mlua::Result<()> {
    let _ = ensure_log_listener(lua, ctx);
    let Some(queues) = lua.app_data_ref::<DebrisQueues>().map(|queues| queues.clone()) else {
        return Ok(());
    };
    let due = {
        let mut queues = queues.borrow_mut();
        queues.retain(|_, (world, _)| world.strong_count() > 0);
        let key = world_key(ctx);
        let weak_ctx = Rc::downgrade(ctx);
        let Some((stored_world, queue)) = queues.get_mut(&key) else {
            return Ok(());
        };
        if !Weak::ptr_eq(stored_world, &weak_ctx) {
            queues.remove(&key);
            return Ok(());
        }
        let now = Instant::now();
        let world_ref = ctx.borrow();
        let mut due = Vec::new();
        queue.retain(|item| {
            if !world_ref.nodes.is_live(&item.instance_id) {
                false
            } else if item.deadline <= now {
                due.push(item.instance_id.clone());
                false
            } else {
                true
            }
        });
        drop(world_ref);
        if queue.is_empty() {
            queues.remove(&key);
        }
        due
    };
    let mut first_error = None;
    for id in due {
        if let Err(error) = world::destroy_instance(lua, ctx, &id) {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn collect_args(values: MultiValue) -> Vec<Value> {
    values.into_iter().collect()
}

fn expected(class: &str, method: &str) -> mlua::Error {
    mlua::Error::RuntimeError(format!("{method} requires {class}"))
}

/// A tag argument the way Roblox reads one (checked on a server): strings
/// as they are (even ""), nil is "Argument N missing or nil", and anything else
/// is read as `reflected_string_arg` does.
fn tag_arg(lua: &Lua, value: &Value, position: usize, nil_position: usize) -> mlua::Result<String> {
    match value {
        Value::Nil => Err(mlua::Error::RuntimeError(format!(
            "Argument {nil_position} missing or nil"
        ))),
        Value::String(value) => {
            let bytes = value.as_bytes();
            if bytes.len() > 65_536 || bytes.contains(&0) {
                return Err(mlua::Error::RuntimeError(
                    "tag must be UTF-8 without NUL and at most 65536 bytes".into(),
                ));
            }
            Ok(value.to_str()?.to_string())
        }
        other => reflected_string_arg(lua, other, position),
    }
}

/// A non-nil value passed where Roblox's reflection expects a string (checked
/// on a server with tags and GetService): a string up to its first NUL, a
/// number as its "%.20g" text ("5", "0.10000000000000000555", "1e+20", "-0",
/// "NAN", "INF"); any other value becomes text with a warning "argument #N
/// expects a string, but T was passed": true -> "true", any table -> "{}",
/// an Instance -> "Instance", an EnumItem -> its Name, a function ->
/// "function", a thread, Enum, Enums or plain userdata -> "nil", datatypes
/// and buffers -> tostring.
pub(crate) fn reflected_string_arg(lua: &Lua, value: &Value, position: usize) -> mlua::Result<String> {
    let text = match value {
        Value::Nil => return Ok("nil".to_owned()),
        Value::String(value) => {
            let bytes = value.as_bytes();
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            return Ok(String::from_utf8_lossy(&bytes[..end]).into_owned());
        }
        Value::Integer(i) => return Ok(i.to_string()),
        // printf "%.20g" with upper-case specials (checked: 0.1 is
        // "0.10000000000000000555", 1e20 "1e+20", inf "INF").
        Value::Number(n) if n.is_nan() => return Ok("NAN".to_owned()),
        Value::Number(n) if n.is_infinite() => {
            return Ok(if *n > 0.0 { "INF" } else { "-INF" }.to_owned())
        }
        Value::Number(n) => {
            let mut buffer = [0u8; 64];
            let len = unsafe {
                libc::snprintf(buffer.as_mut_ptr().cast(), buffer.len(), c"%.20g".as_ptr(), *n)
            };
            return Ok(String::from_utf8_lossy(&buffer[..(len.max(0) as usize).min(buffer.len() - 1)]).into_owned());
        }
        Value::Boolean(b) => b.to_string(),
        Value::Table(_) => "{}".to_owned(),
        Value::Function(_) => "function".to_owned(),
        Value::Thread(_) => "nil".to_owned(),
        Value::Buffer(buffer) => format!("buffer {{ Size = {} }}", buffer.len()),
        Value::UserData(_) if world::instance_id(value).is_some() => "Instance".to_owned(),
        Value::UserData(item) if super::enums::enum_item_type(item).is_some() => {
            super::enums::enum_item_name(item)?
        }
        other if matches!(
            world::luau_typeof(lua, other).as_str(),
            "Enum" | "Enums" | "userdata" | "RBXScriptSignal"
        ) => "nil".to_owned(),
        other => {
            let stringify: mlua::Function = lua.globals().get("tostring")?;
            stringify.call::<mlua::LuaString>(other.clone())?.to_string_lossy().to_string()
        }
    };
    super::source_helpers::engine_warning_with_stack(
        lua,
        &format!(
            "argument #{position} expects a string, but {} was passed",
            world::luau_typeof(lua, value)
        ),
    )?;
    Ok(text)
}

fn is_in_datamodel_with_root(world: &world::World, id: &str, root: &str) -> bool {
    let mut current = Some(id.to_owned());
    let mut remaining = world.nodes.len().saturating_add(1);
    while let Some(node_id) = current {
        if node_id == root {
            return true;
        }
        if remaining == 0 {
            return false;
        }
        remaining -= 1;
        current = world.nodes.parent(&node_id).flatten();
    }
    false
}

fn is_in_datamodel(ctx: &WorldRef, id: &str) -> bool {
    let world = ctx.borrow();
    let Some(root) = world.nodes.first_live_id_of_class("DataModel") else {
        return false;
    };
    is_in_datamodel_with_root(&world, id, &root)
}

fn projected_tags(projected: &crate::engine_world_projection::ProjectedNode) -> Vec<String> {
    use rove_client_core::world::ReadOnlyField;
    match projected.raw().metadata_section("collection_tags") {
        ReadOnlyField::Value(Json::Array(items)) => items
            .iter()
            .filter_map(Json::as_str)
            .map(ToOwned::to_owned)
            .collect(),
        _ => match projected.section("collection_tags") {
            Ok(ReadOnlyField::Value(Json::Array(items))) => items
                .iter()
                .filter_map(Json::as_str)
                .map(ToOwned::to_owned)
                .collect(),
            _ => Vec::new(),
        },
    }
}

fn node_tags_known(world: &world::World, id: &str) -> bool {
    if let Some(node) = world.nodes.peek(id) {
        return node.collection_tags_known;
    }
    let Some(projected) = world.nodes.projected(id) else {
        return false;
    };
    projected
        .raw()
        .record_field("collection_tags_known")
        .and_then(|value| value.as_bool())
        .unwrap_or_else(|| {
            matches!(
                projected.raw().metadata_section("collection_tags"),
                rove_client_core::world::ReadOnlyField::Value(Json::Array(_))
            )
        })
}

fn read_tags(ctx: &WorldRef, id: &str) -> mlua::Result<Vec<String>> {
    let world = ctx.borrow();
    if !world.nodes.contains_key(id) {
        return Err(mlua::Error::RuntimeError(
            "tag target is not in this world".into(),
        ));
    }
    // Roblox (checked): tags still work on a destroyed instance (AddTag,
    // HasTag, RemoveTag, GetTags all succeed), so no "destroyed" error here.
    // Tags the server never sent for this instance are almost always none;
    // Roblox scripts reading them never see an error.
    if !node_tags_known(&world, id) {
        return Ok(Vec::new());
    }
    if let Some(node) = world.nodes.peek(id) {
        if !node.collection_tags.is_empty() || node.local_revision != 0 || node.data.is_some() {
            return Ok(node.collection_tags.clone());
        }
        if let Some(projected) = &node.projected {
            return Ok(projected_tags(projected));
        }
        return Ok(Vec::new());
    }
    Ok(world
        .nodes
        .projected(id)
        .map(projected_tags)
        .unwrap_or_default())
}

fn fire_tag(lua: &Lua, ctx: &WorldRef, id: &str, tag: &str, added: bool) -> mlua::Result<()> {
    let service = ctx.borrow().services.get("CollectionService").cloned();
    if let Some(service) = service {
        let args = MultiValue::from_vec(vec![world::instance(lua, ctx, id)?]);
        super::signals::fire(
            lua,
            ctx,
            &service,
            &format!("tag-{}:{tag}", if added { "added" } else { "removed" }),
            args,
        )?;
    }
    Ok(())
}

fn change_tag(lua: &Lua, ctx: &WorldRef, id: &str, tag: &str, add: bool) -> mlua::Result<()> {
    let mut tags = read_tags(ctx, id)?;
    let already_present = tags.iter().any(|existing| existing == tag);
    if already_present == add {
        return Ok(());
    }
    if add {
        if tags.len() >= 256 {
            return Err(mlua::Error::RuntimeError(
                "instance tag limit exceeded".into(),
            ));
        }
        tags.push(tag.to_owned());
        tags.sort();
    } else {
        tags.retain(|existing| existing != tag);
    }
    let actor_internal_revision = world::uses_actor_namespace(ctx);
    let base_local_revision = world::bump_local_revision(ctx, id)?;
    {
        let mut world = ctx.borrow_mut();
        let node = world
            .nodes
            .get_mut(id)
            .ok_or_else(|| mlua::Error::RuntimeError("tag target is not in this world".into()))?;
        node.collection_tags = tags.clone();
        node.collection_tags_known = true;
        let mut mutation = json!({"kind":"set_tags","id":id,"tags":tags});
        if actor_internal_revision {
            mutation["_base_local_revision"] = json!(base_local_revision);
            mutation["_result_local_revision"] = json!(node.local_revision);
        }
        world
            .effects
            .entry("mutations")
            .or_insert_with(|| Json::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| mlua::Error::RuntimeError("mutation effect list is invalid".into()))?
            .push(mutation);
    }
    if is_in_datamodel(ctx, id) {
        fire_tag(lua, ctx, id, tag, add)?;
    }
    Ok(())
}

/// `GetTagged` answers for one world at one node-map epoch.
#[derive(Default)]
struct TaggedCache {
    key: (usize, u64),
    tags: HashMap<String, Rc<[String]>>,
}

fn collection_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    let values = collect_args(args);
    if ctx.borrow().nodes.class_name(id) != Some("CollectionService") {
        return Err(expected("CollectionService", method));
    }
    let mut out = MultiValue::new();
    match method {
        "AddTag" | "RemoveTag" | "HasTag" | "GetTags" => {
            let Some(target_value) = values.first() else {
                return Err(mlua::Error::RuntimeError(
                    "expected tag target Instance".into(),
                ));
            };
            if !world::instance_belongs_to(target_value, ctx) {
                return Err(mlua::Error::RuntimeError(
                    "tag target belongs to a different world".into(),
                ));
            }
            let target = world::instance_id(target_value)
                .ok_or_else(|| mlua::Error::RuntimeError("expected tag target Instance".into()))?;
            if !ctx.borrow().nodes.contains_key(&target) {
                return Err(mlua::Error::RuntimeError(
                    "tag target belongs to a different world".into(),
                ));
            }
            match method {
                "GetTags" => {
                    if values.len() != 1 {
                        return Err(mlua::Error::RuntimeError(
                            "GetTags expects one Instance".into(),
                        ));
                    }
                    let tags = read_tags(ctx, &target)?;
                    let table = lua.create_table_with_capacity(tags.len(), 0)?;
                    for (i, tag) in tags.iter().enumerate() {
                        table.raw_set(i + 1, tag.as_str())?;
                    }
                    out.push_back(Value::Table(table));
                }
                _ => {
                    if values.len() != 2 {
                        return Err(mlua::Error::RuntimeError(format!(
                            "{method} expects an Instance and tag"
                        )));
                    }
                    // Roblox (checked): HasTag(x, nil) is "Argument 3 missing or nil".
                    let tag = tag_arg(lua, &values[1], 2, 3)?;
                    match method {
                        "AddTag" => change_tag(lua, ctx, &target, &tag, true)?,
                        "RemoveTag" => change_tag(lua, ctx, &target, &tag, false)?,
                        "HasTag" => out.push_back(Value::Boolean(
                            read_tags(ctx, &target)?.iter().any(|t| t == &tag),
                        )),
                        _ => unreachable!(),
                    }
                }
            }
        }
        "GetTagged" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError("GetTagged expects a tag".into()));
            }
            let tag = tag_arg(lua, &values[0], 1, 1)?;
            let tagged: Rc<[String]> = {
                let world = ctx.borrow();
                // Answers are reused while the node map is unchanged (its epoch moves on
                // every node mutation, local or received); each call was a pass over
                // every record, and games call GetTagged in loops while loading.
                let key = (Rc::as_ptr(ctx) as usize, world.nodes.epoch());
                let cached = lua.app_data_ref::<TaggedCache>().and_then(|cache| {
                    (cache.key == key).then(|| cache.tags.get(&tag).cloned()).flatten()
                });
                match cached {
                    Some(ids) => ids,
                    None => {
                        let ids: Rc<[String]> = if let Some(root) = world.nodes.first_live_id_of_class("DataModel") {
                            world
                                .nodes
                                .live_ids_with_tag(&tag)
                                .filter(|node_id| {
                                    node_tags_known(&world, node_id)
                                        && is_in_datamodel_with_root(&world, node_id, &root)
                                })
                                .map(str::to_owned)
                                .collect()
                        } else {
                            Rc::from(Vec::new())
                        };
                        let mut cache = lua.remove_app_data::<TaggedCache>().unwrap_or_default();
                        if cache.key != key || cache.tags.len() >= 64 {
                            cache.key = key;
                            cache.tags.clear();
                        }
                        cache.tags.insert(tag.clone(), ids.clone());
                        lua.set_app_data(cache);
                        ids
                    }
                }
            };
            let table = lua.create_table_with_capacity(tagged.len(), 0)?;
            for (i, node) in tagged.iter().enumerate() {
                table.raw_set(i + 1, world::instance(lua, ctx, node)?)?;
            }
            out.push_back(Value::Table(table));
        }
        "GetAllTags" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetAllTags takes no arguments".into(),
                ));
            }
            let tags: BTreeSet<String> = {
                use rove_client_core::world::ReadOnlyField;
                let world = ctx.borrow();
                let mut collected = BTreeSet::new();
                if let Some(root) = world.nodes.first_live_id_of_class("DataModel") {
                    for node_id in world.nodes.ids() {
                        if !world.nodes.is_live(node_id) {
                            continue;
                        }
                        if let Some(node) = world.nodes.peek(node_id) {
                            if !node.collection_tags_known {
                                continue;
                            }
                            if !node.collection_tags.is_empty() {
                                if is_in_datamodel_with_root(&world, node_id, &root) {
                                    for tag in &node.collection_tags {
                                        collected.insert(tag.clone());
                                    }
                                }
                            } else if node.local_revision == 0 && node.data.is_none() {
                                if let Some(projected) = &node.projected {
                                    let items = projected_tags(projected);
                                    if !items.is_empty()
                                        && is_in_datamodel_with_root(&world, node_id, &root)
                                    {
                                        collected.extend(items);
                                    }
                                }
                            }
                        } else if let Some(projected) = world.nodes.projected(node_id) {
                            let has_non_empty = match projected.raw().metadata_section("collection_tags") {
                                ReadOnlyField::Value(Json::Array(ref items)) => !items.is_empty(),
                                _ => false,
                            };
                            if has_non_empty
                                && node_tags_known(&world, node_id)
                                && is_in_datamodel_with_root(&world, node_id, &root)
                            {
                                collected.extend(projected_tags(projected));
                            }
                        }
                    }
                }
                collected
            };
            let table = lua.create_table_with_capacity(tags.len(), 0)?;
            for (i, tag) in tags.iter().enumerate() {
                table.raw_set(i + 1, tag.as_str())?;
            }
            out.push_back(Value::Table(table));
        }
        "GetInstanceAddedSignal" | "GetInstanceRemovedSignal" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects one tag"
                )));
            }
            let tag = tag_arg(lua, &values[0], 1, 1)?;
            let event = format!(
                "tag-{}:{tag}",
                if method == "GetInstanceAddedSignal" {
                    "added"
                } else {
                    "removed"
                }
            );
            out.push_back(super::signals::signal(lua, ctx, id, &event)?);
        }
        _ => return Err(expected("CollectionService", method)),
    }
    Ok(out)
}

fn instance_tag_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "GetTags" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetTags takes no arguments".into(),
                ));
            }
            let tags = read_tags(ctx, id)?;
            let table = lua.create_table_with_capacity(tags.len(), 0)?;
            for (i, tag) in tags.iter().enumerate() {
                table.raw_set(i + 1, tag.as_str())?;
            }
            out.push_back(Value::Table(table));
        }
        "AddTag" | "RemoveTag" | "HasTag" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects one tag"
                )));
            }
            let tag = tag_arg(lua, &values[0], 1, 1)?;
            match method {
                "AddTag" => change_tag(lua, ctx, id, &tag, true)?,
                "RemoveTag" => change_tag(lua, ctx, id, &tag, false)?,
                "HasTag" => out.push_back(Value::Boolean(
                    read_tags(ctx, id)?.iter().any(|t| t == &tag),
                )),
                _ => unreachable!(),
            }
        }
        _ => return Err(expected("Instance", method)),
    }
    Ok(out)
}

fn debris_add_item(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("Debris") || !world.nodes.is_live(id) {
            return Err(expected("Debris", "AddItem"));
        }
    }
    let values = collect_args(args);
    let Some(item) = values.first() else {
        return Err(mlua::Error::RuntimeError(
            "Debris:AddItem expects an Instance or nil".into(),
        ));
    };
    if values.len() > 2 {
        return Err(mlua::Error::RuntimeError(
            "Debris:AddItem accepts at most two arguments".into(),
        ));
    }
    let seconds = match values.get(1) {
        None | Some(Value::Nil) => 10.0,
        Some(Value::Integer(value)) => *value as f64,
        Some(Value::Number(value)) => *value,
        _ => {
            return Err(mlua::Error::RuntimeError(
                "lifetime must be a number".into(),
            ))
        }
    };
    if !seconds.is_finite() {
        return Err(mlua::Error::RuntimeError("lifetime must be finite".into()));
    }
    if matches!(item, Value::Nil) {
        return Ok(MultiValue::new());
    }
    let item_id = world::instance_id(item)
        .ok_or_else(|| mlua::Error::RuntimeError("Debris:AddItem expects an Instance".into()))?;
    if !world::instance_belongs_to(item, ctx) || !ctx.borrow().nodes.contains_key(&item_id) {
        return Err(mlua::Error::RuntimeError(
            "item belongs to a different world".into(),
        ));
    }
    if !ctx.borrow().nodes.is_live(&item_id) {
        return Ok(MultiValue::new());
    }
    let queues = debris_queues(lua);
    // Very large finite lifetimes are bounded to avoid Duration overflow.
    let delay = Duration::from_secs_f64(seconds.clamp(0.0, 1.0e9));
    let evicted = {
        let mut queues = queues.borrow_mut();
        queues.retain(|_, (world, _)| world.strong_count() > 0);
        let key = world_key(ctx);
        let weak_ctx = Rc::downgrade(ctx);
        let replace = queues
            .get(&key)
            .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak_ctx));
        if replace {
            queues.remove(&key);
        }
        let (_, queue) = queues
            .entry(key)
            .or_insert_with(|| (weak_ctx, VecDeque::new()));
        {
            let world_ref = ctx.borrow();
            queue.retain(|queued| world_ref.nodes.is_live(&queued.instance_id));
        }
        let evicted = if queue.len() >= MAX_DEBRIS_ITEMS {
            queue.pop_front()
        } else {
            None
        };
        queue.push_back(ScheduledDebris {
            instance_id: item_id,
            deadline: Instant::now() + delay,
        });
        evicted
    };
    if let Some(oldest) = evicted {
        world::destroy_instance(lua, ctx, &oldest.instance_id)?;
    }
    Ok(MultiValue::new())
}

fn stats_item_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !args.is_empty() {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} takes no arguments"
        )));
    }
    let is_data_ping = {
        let world = ctx.borrow();
        let Some(class_name) = world.nodes.class_name(id) else {
            return Err(mlua::Error::RuntimeError("StatsItem is unavailable".into()));
        };
        if class_name != "StatsItem" {
            return Err(expected("StatsItem", method));
        }
        world.nodes.name_matches(id, "Data Ping")
    };
    let measured_rtt = if is_data_ping {
        ctx.borrow()
            .snapshot
            .get("session_stats")
            .and_then(|stats| stats.get("network_rtt_ms"))
            .and_then(Json::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
    } else {
        None
    };
    let mut out = MultiValue::new();
    match method {
        "GetValue" => {
            if let Some(value) = measured_rtt {
                out.push_back(Value::Number(value));
            } else {
                out.push_back(values::from_json(
                    lua,
                    &world::get_property(ctx, id, "Value")?,
                )?);
            }
        }
        "GetValueString" => {
            let value = if let Some(value) = measured_rtt {
                format!("{value:.3} ms")
            } else {
                world::get_property(ctx, id, "ValueString")?
                    .as_str()
                    .map(ToOwned::to_owned)
                    .ok_or_else(|| {
                        mlua::Error::RuntimeError(
                            "StatsItem value string is unavailable in snapshot".into(),
                        )
                    })?
            };
            out.push_back(Value::String(lua.create_string(value)?));
        }
        _ => return Err(expected("StatsItem", method)),
    }
    Ok(out)
}

fn stats_network(lua: &Lua, ctx: &WorldRef, id: &str) -> mlua::Result<Option<Value>> {
    if ctx.borrow().nodes.class_name(id) != Some("Stats") {
        return Ok(None);
    }
    fn item(lua: &Lua, ctx: &WorldRef, parent: &str, name: &str) -> mlua::Result<String> {
        if let Some(child) = world::children(ctx, parent).into_iter().find(|child| {
            ctx.borrow().nodes.name_matches(child, name)
        }) { return Ok(child); }
        // Engine-owned StatsItems are not script-creatable. No default numeric
        // value is supplied: GetValue still requires an actual measurement.
        let value = world::create_internal_node(lua, ctx, "StatsItem", Some(parent), Default::default())?;
        let reference = values::to_json(lua, &value)?;
        let id = reference["$ref"].as_str().ok_or_else(|| expected("StatsItem", "Network"))?;
        world::set_property(lua, ctx, id, "Name", json!(name))?;
        Ok(id.to_owned())
    }
    let network = item(lua, ctx, id, "Network")?;
    let server = item(lua, ctx, &network, "ServerStatsItem")?;
    item(lua, ctx, &server, "Data Ping")?;
    Ok(Some(world::instance(lua, ctx, &network)?))
}

fn text_service_get_text_size(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if ctx.borrow().nodes.class_name(id) != Some("TextService") {
        return Err(expected("TextService", "GetTextSize"));
    }
    let args = collect_args(args);
    if args.len() != 4 {
        return Err(mlua::Error::RuntimeError(
            "GetTextSize expects text, fontSize, font and frameSize".into(),
        ));
    }
    let Value::String(text) = &args[0] else {
        return Err(mlua::Error::RuntimeError("text must be a string".into()));
    };
    let text = text.to_str()?;
    if text.as_bytes().len() > 4096 || text.as_bytes().contains(&0) {
        return Err(mlua::Error::RuntimeError(
            "text must be valid UTF-8 up to 4096 bytes without NUL".into(),
        ));
    }
    let size = match &args[1] {
        Value::Integer(value) => *value as f64,
        Value::Number(value) => *value,
        _ => {
            return Err(mlua::Error::RuntimeError(
                "fontSize must be a number".into(),
            ))
        }
    };
    // Roblox (checked): any size measures. 14.5 works, sizes over 1000 work,
    // and 0, negative or non-finite sizes measure 0, 0 (no error).
    let zero_size = !size.is_finite() || size <= 0.0;
    let Value::UserData(frame) = &args[3] else {
        return Err(mlua::Error::RuntimeError(
            "frameSize must be Vector2".into(),
        ));
    };
    let frame = frame
        .borrow::<super::numeric::Vector2>()
        .map_err(|_| mlua::Error::RuntimeError("frameSize must be Vector2".into()))?;
    // Roblox (checked): any frame is accepted; one that is not a positive
    // finite width (math.huge, NaN, negative) does not wrap. Adopt Me
    // measures its loading text with Vector2.new(1e999, 1e999).
    let wrap_width = if frame.x.is_finite() && frame.x > 0.0 {
        f64::from(frame.x).min(32768.0)
    } else {
        32768.0
    };
    if zero_size {
        let vector = super::numeric::push_vector2(lua, 0.0, 0.0)?;
        return Ok(MultiValue::from_vec(vec![Value::UserData(vector)]));
    }
    let size = size.min(100_000.0);
    let font_enum = match super::enums::cast_enum_arg(lua, "Font", Some(&args[2]), 3) {
        Ok(value) => value,
        Err(err) => match &args[2] {
            Value::String(text) => super::enums::enum_item(lua, "Font", &text.to_string_lossy())
                .and_then(|item| super::enums::enum_item_value(&item))
                .map_err(|_| err)?,
            _ => return Err(err),
        },
    };
    let &(name, weight, style) = usize::try_from(font_enum)
        .ok()
        .and_then(|index| super::misc_values::LEGACY_FONTS.get(index))
        .ok_or_else(|| {
            mlua::Error::RuntimeError(
                "Enum.Font.Unknown can't be passed to TextService:GetTextSize".into(),
            )
        })?;
    let request = json!({
        "request_id":1,"kind":"bounds","text":text.as_ref(),"size":size,
        "width":wrap_width,
        "font":{"family":format!("rbxasset://fonts/families/{name}.json"),"weight":weight,"style":style}
    });
    let raw = serde_json::to_vec(&request).map_err(mlua::Error::external)?;
    let bounds = crate::engine_text_measure::measure(&raw).map_err(mlua::Error::RuntimeError)?;
    let vector = super::numeric::push_vector2(lua, bounds[0], bounds[1])?;
    Ok(MultiValue::from_vec(vec![Value::UserData(vector)]))
}

fn players(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    let values = collect_args(args);
    let list = {
        let world = ctx.borrow();
        let Some(class_name) = world.nodes.class_name(id) else {
            return Err(mlua::Error::RuntimeError("instance is not in this world".into()));
        };
        if class_name != "Players" {
            return Err(expected("Players", method));
        }
        drop(world);
        world::children(ctx, id)
            .into_iter()
            .filter(|child| ctx.borrow().nodes.class_name(child) == Some("Player"))
            .collect::<Vec<_>>()
    };
    let mut result = MultiValue::new();
    match method {
        "GetPlayers" | "getPlayers" | "players" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetPlayers takes no arguments".into(),
                ));
            }
            let table = lua.create_table_with_capacity(list.len(), 0)?;
            for (index, player) in list.iter().enumerate() {
                table.raw_set(index + 1, world::instance(lua, ctx, player)?)?;
            }
            result.push_back(Value::Table(table));
        }
        "GetPlayerByUserId" => {
            // Roblox (checked): the argument is cast to an int64 like any
            // reflected parameter: 1.5 -> 1, "123" -> 123, true -> 1, and an
            // unknown id gives nil. Only a missing argument or an uncastable
            // value errors ("Unable to cast string to User"); extra
            // arguments are ignored.
            let requested = match values.first() {
                None | Some(Value::Nil) => {
                    return Err(mlua::Error::RuntimeError("Argument 1 missing or nil".into()))
                }
                Some(Value::Integer(value)) => *value as f64,
                Some(Value::Number(value)) => value.trunc(),
                Some(Value::Boolean(value)) => f64::from(u8::from(*value)),
                Some(Value::String(text)) => match text
                    .to_str()
                    .ok()
                    .and_then(|t| t.trim().parse::<f64>().ok())
                    .filter(|n| n.is_finite())
                {
                    Some(n) => n.trunc(),
                    None => {
                        return Err(mlua::Error::RuntimeError(
                            "Unable to cast string to User".into(),
                        ))
                    }
                },
                Some(Value::Table(table)) => {
                    let kind = if table.raw_len() > 0 { "Array" } else { "Dictionary" };
                    return Err(mlua::Error::RuntimeError(format!("Unable to cast {kind} to User")));
                }
                Some(other) => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "Unable to cast {} to User",
                        world::luau_typeof(lua, other)
                    )))
                }
            };
            let found = list.into_iter().find(|player| {
                world::get_property(ctx, player, "UserId")
                    .ok()
                    .and_then(|value| value.as_f64())
                    .is_some_and(|v| v == requested)
            });
            result.push_back(match found {
                Some(player) => world::instance(lua, ctx, &player)?,
                None => Value::Nil,
            });
        }
        "GetPlayerFromCharacter" => {
            let Some(character_value) = values.first() else {
                return Err(mlua::Error::RuntimeError(
                    "GetPlayerFromCharacter expects an Instance".into(),
                ));
            };
            if !world::instance_belongs_to(character_value, ctx) {
                return Err(mlua::Error::RuntimeError(
                    "character belongs to a different world".into(),
                ));
            }
            let character = world::instance_id(character_value).ok_or_else(|| {
                mlua::Error::RuntimeError("GetPlayerFromCharacter expects an Instance".into())
            })?;
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "GetPlayerFromCharacter expects one argument".into(),
                ));
            }
            if !ctx.borrow().nodes.contains_key(&character) {
                return Err(mlua::Error::RuntimeError(
                    "character belongs to a different world".into(),
                ));
            }
            if !world::is_a(ctx, &character, "Model") {
                result.push_back(Value::Nil);
                return Ok(result);
            }
            let found = list.into_iter().find(|player| {
                world::get_property(ctx, player, "Character")
                    .ok()
                    .and_then(|v| v.get("$ref").and_then(Json::as_str).map(ToOwned::to_owned))
                    .as_deref()
                    == Some(character.as_str())
            });
            result.push_back(match found {
                Some(player) => world::instance(lua, ctx, &player)?,
                None => Value::Nil,
            });
        }
        _ => return Err(expected("Players", method)),
    }
    Ok(result)
}

fn player_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    let values = collect_args(args);
    {
        let world = ctx.borrow();
        let Some(class_name) = world.nodes.class_name(id) else {
            return Err(mlua::Error::RuntimeError("instance is not in this world".into()));
        };
        if class_name != "Player" {
            return Err(expected("Player", method));
        }
    }
    let mut result = MultiValue::new();
    match method {
        "DistanceFromCharacter" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "DistanceFromCharacter expects one Vector3".into(),
                ));
            }
            let Some(Value::Vector(point)) = values.first() else {
                return Err(mlua::Error::RuntimeError(
                    "DistanceFromCharacter expects Vector3".into(),
                ));
            };
            let character = world::get_property(ctx, id, "Character")?;
            let Some(character_id) = character.get("$ref").and_then(Json::as_str) else {
                if character.is_null() {
                    result.push_back(Value::Number(0.0));
                    return Ok(result);
                }
                return Err(mlua::Error::RuntimeError(
                    "Character is unavailable in snapshot".into(),
                ));
            };
            let mut root = world::children(ctx, character_id)
                .into_iter()
                .find(|child| ctx.borrow().nodes.name_matches(child, "HumanoidRootPart"));
            if root.is_none() {
                root = world::get_property(ctx, character_id, "PrimaryPart")
                    .ok()
                    .and_then(|value| {
                        value
                            .get("$ref")
                            .and_then(Json::as_str)
                            .map(ToOwned::to_owned)
                    });
            }
            let Some(root) = root else {
                result.push_back(Value::Number(0.0));
                return Ok(result);
            };
            if !world::is_a(ctx, &root, "BasePart") {
                result.push_back(Value::Number(0.0));
                return Ok(result);
            }
            let position = world::get_property(ctx, &root, "Position")?;
            let coords = position
                .get("$vector3")
                .and_then(Json::as_array)
                .filter(|v| v.len() == 3)
                .ok_or_else(|| {
                    mlua::Error::RuntimeError("HumanoidRootPart.Position is unavailable".into())
                })?;
            let xyz = [
                coords[0]
                    .as_f64()
                    .ok_or_else(|| mlua::Error::RuntimeError("position x is unavailable".into()))?,
                coords[1]
                    .as_f64()
                    .ok_or_else(|| mlua::Error::RuntimeError("position y is unavailable".into()))?,
                coords[2]
                    .as_f64()
                    .ok_or_else(|| mlua::Error::RuntimeError("position z is unavailable".into()))?,
            ];
            let delta = [
                f64::from(point.x()) - xyz[0],
                f64::from(point.y()) - xyz[1],
                f64::from(point.z()) - xyz[2],
            ];
            result.push_back(Value::Number(
                (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt(),
            ));
        }
        "GetMouse" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetMouse takes no arguments".into(),
                ));
            }
            if local_player_id(ctx).as_deref() != Some(id) {
                return Err(mlua::Error::RuntimeError(
                    "GetMouse requires LocalPlayer".into(),
                ));
            }
            let mouse_id = local_mouse(lua, ctx, id)?;
            result.push_back(world::instance(lua, ctx, &mouse_id)?);
        }
        "GetNetworkPing" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetNetworkPing takes no arguments".into(),
                ));
            }
            // Roblox keeps the ping as a float (Player+0x588, set from the
            // network stats every 0.5 s as RTT ms / 1000, not halved), so
            // the value scripts see is single precision.
            let ping_secs = resolve_network_ping_seconds(ctx) as f32 as f64;
            result.push_back(Value::Number(ping_secs));
        }
        "IsFriendsWith" => {
            let requested_uid = exact_i64_arg(&values, "IsFriendsWith", "userId")?;
            let own_uid = world::get_property(ctx, id, "UserId")
                .ok()
                .and_then(|v| {
                    v.as_i64().or_else(|| {
                        v.as_f64()
                            .filter(|n| n.is_finite() && n.fract() == 0.0)
                            .map(|n| n as i64)
                    })
                });
            let is_friend = if own_uid == Some(requested_uid) {
                false
            } else {
                player_friend_override(ctx, id, requested_uid)
            };
            result.push_back(Value::Boolean(is_friend));
        }
        "IsInGroup" => {
            let group_id = exact_i64_arg(&values, "IsInGroup", "groupId")?;
            let (in_group, _, _) = player_group_info(ctx, id, group_id);
            result.push_back(Value::Boolean(in_group));
        }
        "GetRankInGroup" => {
            let group_id = exact_i64_arg(&values, "GetRankInGroup", "groupId")?;
            let (_, rank, _) = player_group_info(ctx, id, group_id);
            result.push_back(Value::Integer(rank));
        }
        "GetRoleInGroup" => {
            let group_id = exact_i64_arg(&values, "GetRoleInGroup", "groupId")?;
            let (_, _, role) = player_group_info(ctx, id, group_id);
            result.push_back(Value::String(lua.create_string(&role)?));
        }
        "HasAppearanceLoaded" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "HasAppearanceLoaded takes no arguments".into(),
                ));
            }
            let loaded = world::get_property(ctx, id, "CharacterAppearanceLoaded")
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            result.push_back(Value::Boolean(loaded));
        }
        "ClearCharacterAppearance" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "ClearCharacterAppearance takes no arguments".into(),
                ));
            }
            clear_character_appearance(lua, ctx, id)?;
        }
        _ => return Err(expected("Player", method)),
    }
    Ok(result)
}

fn exact_i64_arg(values: &[Value], method: &str, name: &str) -> mlua::Result<i64> {
    if values.len() != 1 {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} expects one {name} integer argument"
        )));
    }
    match &values[0] {
        Value::Integer(n) => Ok(*n),
        Value::Number(n)
            if n.is_finite()
                && n.fract() == 0.0
                && *n >= i64::MIN as f64
                && *n <= i64::MAX as f64 =>
        {
            Ok(*n as i64)
        }
        _ => Err(mlua::Error::RuntimeError(format!(
            "{method} expects an integer {name}"
        ))),
    }
}

fn resolve_network_ping_seconds(ctx: &WorldRef) -> f64 {
    let session_rtt_ms = {
        let world = ctx.borrow();
        world
            .snapshot
            .get("session_stats")
            .and_then(|stats| stats.get("network_rtt_ms"))
            .and_then(Json::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
    };
    if let Some(ms) = session_rtt_ms {
        return ms / 1000.0;
    }
    let stats_id = {
        let world = ctx.borrow();
        world
            .services
            .get("Stats")
            .filter(|sid| world.nodes.class_name(sid) == Some("Stats") && world.nodes.is_live(sid))
            .cloned()
            .or_else(|| world.nodes.first_live_id_of_class("Stats"))
    };
    if let Some(stats_id) = stats_id {
        let network_id = world::children(ctx, &stats_id)
            .into_iter()
            .find(|c| ctx.borrow().nodes.name_matches(c, "Network"));
        let server_id = network_id.and_then(|nid| {
            world::children(ctx, &nid)
                .into_iter()
                .find(|c| ctx.borrow().nodes.name_matches(c, "ServerStatsItem"))
        });
        let ping_id = server_id.and_then(|sid| {
            world::children(ctx, &sid)
                .into_iter()
                .find(|c| ctx.borrow().nodes.name_matches(c, "Data Ping"))
        });
        if let Some(ping_id) = ping_id {
            if let Ok(val) = world::get_property(ctx, &ping_id, "Value") {
                if let Some(ms) = val.as_f64().filter(|v| v.is_finite() && *v >= 0.0) {
                    return ms / 1000.0;
                }
            }
        }
    }
    0.045
}

fn player_friend_override(ctx: &WorldRef, player_id: &str, target_uid: i64) -> bool {
    let world = ctx.borrow();
    if let Some(list) = world
        .nodes
        .peek(player_id)
        .and_then(|n| n.local_overrides.get("__Friends"))
        .and_then(Json::as_array)
    {
        return list.iter().any(|v| v.as_i64() == Some(target_uid));
    }
    if let Some(list) = world.snapshot.get("friends").and_then(Json::as_array) {
        return list.iter().any(|v| v.as_i64() == Some(target_uid));
    }
    false
}

fn player_group_info(ctx: &WorldRef, player_id: &str, group_id: i64) -> (bool, i64, String) {
    let world = ctx.borrow();
    let key = group_id.to_string();
    let group_entry = world
        .nodes
        .peek(player_id)
        .and_then(|n| n.local_overrides.get("__Groups"))
        .and_then(|g| g.get(&key))
        .or_else(|| world.snapshot.get("groups").and_then(|g| g.get(&key)));
    if let Some(entry) = group_entry {
        let rank = entry
            .get("rank")
            .and_then(Json::as_i64)
            .unwrap_or(1)
            .clamp(0, 255);
        let role = entry
            .get("role")
            .and_then(Json::as_str)
            .unwrap_or(if rank > 0 { "Member" } else { "Guest" })
            .to_owned();
        return (rank > 0, rank, role);
    }
    (false, 0, "Guest".to_owned())
}

fn is_character_appearance_class(ctx: &WorldRef, child_id: &str) -> bool {
    let class_match = {
        let world = ctx.borrow();
        if !world.nodes.is_live(child_id) {
            return false;
        }
        matches!(
            world.nodes.class_name(child_id),
            Some(
                "Accessory"
                    | "Accoutrement"
                    | "Hat"
                    | "Shirt"
                    | "Pants"
                    | "ShirtGraphic"
                    | "BodyColors"
                    | "CharacterMesh"
            )
        )
    };
    class_match
        || world::is_a(ctx, child_id, "Accoutrement")
        || world::is_a(ctx, child_id, "CharacterAppearance")
}

fn clear_character_appearance(lua: &Lua, ctx: &WorldRef, player_id: &str) -> mlua::Result<()> {
    let char_id = world::get_property(ctx, player_id, "Character")
        .ok()
        .and_then(|v| v.get("$ref").and_then(Json::as_str).map(ToOwned::to_owned));
    let Some(char_id) = char_id else {
        return Ok(());
    };
    if !ctx.borrow().nodes.is_live(&char_id) || !world::is_a(ctx, &char_id, "Model") {
        return Ok(());
    }
    let to_remove: Vec<String> = world::children(ctx, &char_id)
        .into_iter()
        .filter(|child_id| is_character_appearance_class(ctx, child_id))
        .collect();
    for child_id in to_remove {
        if ctx.borrow().nodes.is_live(&child_id) {
            world::destroy_instance(lua, ctx, &child_id)?;
        }
    }
    Ok(())
}

fn players_fallback_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("Players") || !world.nodes.is_live(id) {
            return Ok(None);
        }
    }
    if let Ok(val) = world::get_property(ctx, id, key) {
        return world::value_from_json(lua, ctx, &val).map(Some);
    }
    match key {
        "RespawnTime" => Ok(Some(Value::Number(5.0))),
        "MaxPlayers" | "PreferredPlayers" => Ok(Some(Value::Integer(50))),
        "CharacterAutoLoads" => Ok(Some(Value::Boolean(true))),
        _ => Ok(None),
    }
}

fn players_property_setter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    value: Value,
) -> mlua::Result<bool> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("Players") || !world.nodes.is_live(id) {
            return Ok(false);
        }
    }
    match key {
        "MaxPlayers" | "PreferredPlayers" => Err(mlua::Error::RuntimeError(format!(
            "property '{key}' is read-only"
        ))),
        "RespawnTime" => {
            let secs = match value {
                Value::Integer(n) => n as f64,
                Value::Number(n) => n,
                _ => {
                    return Err(mlua::Error::RuntimeError(
                        "Players.RespawnTime must be a non-negative finite number".into(),
                    ))
                }
            };
            if !secs.is_finite() || secs < 0.0 {
                return Err(mlua::Error::RuntimeError(
                    "Players.RespawnTime must be a non-negative finite number".into(),
                ));
            }
            let prev = world::get_property(ctx, id, "RespawnTime")
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(5.0);
            world::set_engine_property(ctx, id, "RespawnTime", json!(secs), None)?;
            if (prev - secs).abs() > f64::EPSILON
                && lua.app_data_ref::<super::signals::SignalHubRef>().is_some()
            {
                world::emit_property_changed_direct(lua, ctx, id, "RespawnTime")?;
            }
            Ok(true)
        }
        "CharacterAutoLoads" => {
            let Value::Boolean(flag) = value else {
                return Err(mlua::Error::RuntimeError(
                    "Players.CharacterAutoLoads must be a boolean".into(),
                ));
            };
            let prev = world::get_property(ctx, id, "CharacterAutoLoads")
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            world::set_engine_property(ctx, id, "CharacterAutoLoads", json!(flag), None)?;
            if prev != flag && lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
                world::emit_property_changed_direct(lua, ctx, id, "CharacterAutoLoads")?;
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn player_on_teleport_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    if key != "OnTeleport" {
        return Ok(None);
    }
    let is_live_player = {
        let world = ctx.borrow();
        world.nodes.class_name(id) == Some("Player") && world.nodes.is_live(id)
    };
    if !is_live_player {
        return Ok(None);
    }
    super::signals::signal(lua, ctx, id, "OnTeleport").map(Some)
}

fn player_on_teleport_readonly_setter(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    _value: Value,
) -> mlua::Result<bool> {
    if key == "OnTeleport" && ctx.borrow().nodes.class_name(id) == Some("Player") {
        return Err(mlua::Error::RuntimeError(
            "property 'OnTeleport' is read-only".into(),
        ));
    }
    Ok(false)
}

/// Stable per-VM PlayerMouse for the LocalPlayer, creating it on first use.
/// Shared by `Player:GetMouse()` and the VirtualUser mouse surface so both see
/// the same instance and coordinate/hit state.
pub(crate) fn local_mouse(lua: &Lua, ctx: &WorldRef, player: &str) -> mlua::Result<String> {
    if lua.app_data_ref::<PlayerMouseCache>().is_none() {
        lua.set_app_data(PlayerMouseCache::default());
    }
    let cache = lua
        .app_data_ref::<PlayerMouseCache>()
        .expect("mouse cache installed")
        .clone();
    let key = (world_key(ctx), player.to_owned());
    let cached = cache.borrow().get(&key).cloned();
    if let Some(cached) = cached.filter(|mouse| ctx.borrow().nodes.is_live(mouse)) {
        return Ok(cached);
    }
    let properties = serde_json::Map::from_iter([
        ("Icon".to_owned(), json!("")),
        ("TargetFilter".to_owned(), Json::Null),
    ]);
    let mouse = world::create_internal_node(lua, ctx, "PlayerMouse", None, properties)?;
    let mouse_id = world::instance_id(&mouse)
        .ok_or_else(|| mlua::Error::RuntimeError("could not create PlayerMouse".into()))?;
    if let Value::UserData(userdata) = mouse {
        userdata.set("Name", "Mouse")?;
        userdata.set("Icon", "")?;
        userdata.set("TargetFilter", Value::Nil)?;
    }
    cache.borrow_mut().insert(key, mouse_id.clone());
    Ok(mouse_id)
}

/// `Players:GetUserThumbnailAsync` returns `(content, isReady)`. There is no
/// CDN fetch here, so report a stable constructed URL and mark it ready.
fn players_thumbnail(lua: &Lua, ctx: &WorldRef, id: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    if ctx.borrow().nodes.class_name(id) != Some("Players") {
        return Err(expected("Players", "GetUserThumbnailAsync"));
    }
    let values = collect_args(args);
    let user_id = values
        .first()
        .and_then(|v| match v {
            Value::Integer(n) => Some(*n),
            Value::Number(n) if n.fract() == 0. => Some(*n as i64),
            _ => None,
        })
        .ok_or_else(|| {
            mlua::Error::RuntimeError("GetUserThumbnailAsync expects a UserId integer".into())
        })?;
    let size = match values.get(2) {
        Some(Value::UserData(item)) => {
            super::enums::enum_item_name(item).unwrap_or_else(|_| "Size420x420".into())
        }
        _ => "Size420x420".to_owned(),
    };
    let dimensions = match size.as_str() {
        "Size150x150" => "150x150",
        "Size180x180" => "180x180",
        "Size352x352" => "352x352",
        _ => "420x420",
    };
    let url = format!(
        "https://www.roblox.com/headshot-thumbnail/image?userId={user_id}&width={dimensions}&height={dimensions}&format=png"
    );
    Ok(MultiValue::from_vec(vec![
        Value::String(lua.create_string(&url)?),
        Value::Boolean(true),
    ]))
}

/// TeleportService:GetArrivingTeleportGui(): the gui a teleport brought along
/// (Roblox, checked: nil when the player didn't arrive by teleport).
fn tp_get_arriving_gui(_: &Lua, _: &WorldRef, _: &str, _: MultiValue) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![Value::Nil]))
}

/// A LocalizationTable's entries as Roblox's GetEntries shape ({Key, Source,
/// Context, Example, Values}): what SetEntries stored, else the server's
/// `Contents` JSON (lower-case keys).
fn localization_entries(ctx: &WorldRef, id: &str) -> Vec<Json> {
    if let Some(Json::Array(list)) = world::stored_property(ctx, id, "__LocalizationEntries") {
        return list;
    }
    let contents = world::get_property(ctx, id, "Contents").ok();
    let parsed = contents
        .as_ref()
        .and_then(Json::as_str)
        .and_then(|text| serde_json::from_str::<Json>(text).ok());
    let Some(Json::Array(raw)) = parsed else { return Vec::new() };
    raw.into_iter()
        .filter_map(|e| {
            let o = e.as_object()?;
            let pick = |a: &str, b: &str| o.get(a).or_else(|| o.get(b)).cloned().unwrap_or(json!(""));
            Some(json!({
                "Key": pick("key", "Key"), "Source": pick("source", "Source"),
                "Context": pick("context", "Context"), "Example": pick("examples", "Example"),
                "Values": o.get("values").or_else(|| o.get("Values")).cloned().unwrap_or(json!({})),
            }))
        })
        .collect()
}

fn translator_locale(ctx: &WorldRef, id: &str) -> String {
    world::get_property(ctx, id, "LocaleId")
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "en-us".into())
}

/// The tables a Translator reads: its own LocalizationTable (GetTranslator),
/// else every LocalizationTable under LocalizationService.
fn translator_tables(ctx: &WorldRef, id: &str) -> Vec<String> {
    if let Some(table) = world::stored_property(ctx, id, "__LocalizationTable")
        .and_then(|v| v.as_str().map(str::to_owned))
    {
        return vec![table];
    }
    let world = ctx.borrow();
    let Some(service) = world.nodes.ids().find(|n| world.nodes.class_name(n) == Some("LocalizationService")).map(str::to_owned) else {
        return Vec::new();
    };
    world
        .nodes
        .ids()
        .filter(|n| world.nodes.class_name(n) == Some("LocalizationTable") && world.nodes.is_live(n))
        .filter(|n| {
            let mut cur = world.nodes.parent(n).flatten();
            while let Some(p) = cur {
                if p == service { return true; }
                cur = world.nodes.parent(&p).flatten();
            }
            false
        })
        .map(str::to_owned)
        .collect()
}

/// The entry's text for `locale`: its translation, or its Source for the
/// table's source locale (or a missing translation).
fn localized_value(ctx: &WorldRef, table: &str, entry: &Json, locale: &str) -> Option<String> {
    let source_locale = world::get_property(ctx, table, "SourceLocaleId")
        .ok()
        .and_then(|v| v.as_str().map(str::to_lowercase))
        .unwrap_or_else(|| "en-us".into());
    let source = entry.get("Source").and_then(Json::as_str).map(str::to_owned);
    if locale.to_lowercase() == source_locale {
        return source;
    }
    entry
        .get("Values")
        .and_then(|v| v.get(locale).or_else(|| v.get(locale.to_lowercase().as_str())))
        .and_then(Json::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .or(source)
}

/// FormatByKey's `{name}` and `{1}` placeholders.
fn fill_placeholders(template: &str, args: &Json) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let name = &after[..close];
        let value = match args {
            Json::Object(map) => map.get(name).cloned(),
            Json::Array(list) => name.parse::<usize>().ok().and_then(|i| list.get(i.wrapping_sub(1)).cloned()),
            _ => None,
        };
        match value {
            Some(Json::String(t)) => out.push_str(&t),
            Some(v) if !v.is_null() => out.push_str(&v.to_string()),
            _ => { out.push('{'); out.push_str(name); out.push('}'); }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// LocalizationService + Translator. Without downloaded translations every
/// Translate/FormatByKey passes the source text straight through, which is
/// what the engine does when no localization table matches.
fn localization_method(lua: &Lua, ctx: &WorldRef, id: &str, kind: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    let class = ctx
        .borrow()
        .nodes
        .class_name(id)
        .map(str::to_owned)
        .unwrap_or_default();
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match (class.as_str(), kind) {
        ("LocalizationService", "GetTranslatorForPlayer" | "GetTranslatorForPlayerAsync") => {
            let translator = world::create_internal_node(
                lua,
                ctx,
                "Translator",
                None,
                serde_json::Map::from_iter([(
                    "LocaleId".to_owned(),
                    json!("en-us"),
                )]),
            )?;
            out.push_back(translator);
        }
        ("LocalizationService", "GetCorescriptLocalizations") => {
            out.push_back(Value::Table(lua.create_table()?));
        }
        ("LocalizationService", "GetTableEntries") => {
            out.push_back(Value::Table(lua.create_table()?));
        }
        ("LocalizationService", "GetIsLoadingInternalTranslations") => {
            out.push_back(Value::Boolean(false));
        }
        ("LocalizationService", "SetRobloxLocaleId" | "StartTextScraper") => {}
        // Roblox (checked): Translate(context, text) returns the matching
        // entry's value for the translator's locale, or the text unchanged;
        // FormatByKey(key, args) fills {name} / {1} from args and errors with
        // "Key <k> not found for locale <l>" when no table has the key.
        ("Translator", "Translate") => {
            // Translate(context, text); a lone string is taken as the text.
            let text = match (values.first(), values.get(1)) {
                (Some(first @ Value::String(_)), None) => first.clone(),
                (_, second) => second.cloned().unwrap_or(Value::Nil),
            };
            let Value::String(source) = &text else {
                out.push_back(text);
                return Ok(out);
            };
            let source = source.to_str()?.to_string();
            let locale = translator_locale(ctx, id);
            let mut result = None;
            for table in translator_tables(ctx, id) {
                if let Some(entry) = localization_entries(ctx, &table)
                    .into_iter()
                    .find(|e| e.get("Source").and_then(Json::as_str) == Some(source.as_str()))
                {
                    result = localized_value(ctx, &table, &entry, &locale);
                    break;
                }
            }
            out.push_back(Value::String(lua.create_string(result.unwrap_or(source))?));
        }
        ("Translator", "FormatByKey") => {
            let key = match values.first() {
                Some(Value::String(k)) => k.to_str()?.to_string(),
                Some(other) => values::to_json(lua, other)?.to_string(),
                None => return Err(mlua::Error::RuntimeError("Argument 1 missing or nil".into())),
            };
            let locale = translator_locale(ctx, id);
            let mut template = None;
            for table in translator_tables(ctx, id) {
                if let Some(entry) = localization_entries(ctx, &table)
                    .into_iter()
                    .find(|e| e.get("Key").and_then(Json::as_str) == Some(key.as_str()))
                {
                    template = localized_value(ctx, &table, &entry, &locale);
                    if template.is_some() {
                        break;
                    }
                }
            }
            let Some(template) = template else {
                return Err(mlua::Error::RuntimeError(format!("Key {key} not found for locale {locale}")));
            };
            let args = match values.get(1) {
                Some(v @ Value::Table(_)) => values::to_json(lua, v)?,
                _ => Json::Null,
            };
            out.push_back(Value::String(lua.create_string(fill_placeholders(&template, &args))?));
        }
        ("LocalizationService", "GetTranslatorForLocaleAsync") => {
            let locale = values.first().map(|v| match v {
                Value::String(s) => s.to_str().map(|s| s.to_string()).unwrap_or_default(),
                other => values::to_json(lua, other).map(|j| j.to_string()).unwrap_or_default(),
            }).unwrap_or_default();
            let translator = world::create_internal_node(
                lua, ctx, "Translator", None,
                serde_json::Map::from_iter([("LocaleId".to_owned(), json!(locale))]),
            )?;
            out.push_back(translator);
        }
        ("LocalizationTable", "GetEntries") => {
            out.push_back(values::from_json(lua, &Json::Array(localization_entries(ctx, id)))?);
        }
        ("LocalizationTable", "SetEntries") => {
            let Some(Value::Table(entries)) = values.first() else {
                return Err(mlua::Error::RuntimeError("Unable to cast value to Array".into()));
            };
            let mut list = Vec::new();
            for entry in entries.clone().sequence_values::<Value>() {
                let Value::Table(entry) = entry? else {
                    return Err(mlua::Error::RuntimeError("Unable to cast value to Dictionary".into()));
                };
                let text = |key: &str| -> mlua::Result<Json> {
                    Ok(match entry.raw_get::<Value>(key)? {
                        Value::String(t) => json!(t.to_str()?.to_string()),
                        _ => json!(""),
                    })
                };
                let mut translations = serde_json::Map::new();
                if let Value::Table(vals) = entry.raw_get::<Value>("Values")? {
                    for pair in vals.pairs::<Value, Value>() {
                        let (k, v) = pair?;
                        if let (Value::String(k), Value::String(v)) = (k, v) {
                            translations.insert(k.to_str()?.to_string(), json!(v.to_str()?.to_string()));
                        }
                    }
                }
                list.push(json!({
                    "Key": text("Key")?, "Source": text("Source")?, "Context": text("Context")?,
                    "Example": text("Example")?, "Values": Json::Object(translations),
                }));
            }
            world::set_engine_property(ctx, id, "__LocalizationEntries", Json::Array(list), None)?;
        }
        // Per-entry editing (Roblox, checked): an entry is identified by
        // (Key, Source, Context); setters create a missing entry, removers of
        // a missing entry or locale do nothing.
        (
            "LocalizationTable",
            "SetEntryValue" | "RemoveEntryValue" | "SetEntryKey" | "SetEntrySource" | "SetEntryContext"
            | "SetEntryExample" | "RemoveEntry" | "RemoveKey" | "RemoveTargetLocale",
        ) => {
            let arity = match kind {
                "SetEntryValue" => 5,
                "RemoveEntryValue" | "SetEntryKey" | "SetEntrySource" | "SetEntryContext" | "SetEntryExample" => 4,
                "RemoveEntry" => 3,
                _ => 1,
            };
            let mut text = Vec::with_capacity(arity);
            for index in 0..arity {
                match values.get(index) {
                    None | Some(Value::Nil) => {
                        return Err(mlua::Error::RuntimeError(format!("Argument {} missing or nil", index + 1)))
                    }
                    Some(v) => text.push(reflected_string_arg(lua, v, index + 1)?),
                }
            }
            let mut entries = localization_entries(ctx, id);
            let matches = |e: &Json, key: &str, source: &str, context: &str| {
                e["Key"] == json!(key) && e["Source"] == json!(source) && e["Context"] == json!(context)
            };
            let find_or_create = |entries: &mut Vec<Json>, key: &str, source: &str, context: &str| -> usize {
                if let Some(i) = entries.iter().position(|e| matches(e, key, source, context)) {
                    return i;
                }
                entries.push(json!({"Key": key, "Source": source, "Context": context, "Example": "", "Values": {}}));
                entries.len() - 1
            };
            match kind {
                "SetEntryValue" => {
                    let i = find_or_create(&mut entries, &text[0], &text[1], &text[2]);
                    if !entries[i]["Values"].is_object() {
                        entries[i]["Values"] = json!({});
                    }
                    entries[i]["Values"][text[3].as_str()] = json!(text[4]);
                }
                "RemoveEntryValue" => {
                    if let Some(e) = entries.iter_mut().find(|e| matches(e, &text[0], &text[1], &text[2])) {
                        if let Some(values) = e["Values"].as_object_mut() {
                            values.remove(&text[3]);
                        }
                    }
                }
                "SetEntryKey" | "SetEntrySource" | "SetEntryContext" | "SetEntryExample" => {
                    let field = &kind["SetEntry".len()..];
                    let i = find_or_create(&mut entries, &text[0], &text[1], &text[2]);
                    entries[i][field] = json!(text[3]);
                }
                "RemoveEntry" => entries.retain(|e| !matches(e, &text[0], &text[1], &text[2])),
                "RemoveKey" => entries.retain(|e| e["Key"] != json!(text[0])),
                _ => {
                    for e in &mut entries {
                        if let Some(values) = e["Values"].as_object_mut() {
                            values.remove(&text[0]);
                        }
                    }
                }
            }
            world::set_engine_property(ctx, id, "__LocalizationEntries", Json::Array(entries), None)?;
        }
        ("LocalizationTable", "GetTranslator") => {
            let locale = values.first().map(|v| match v {
                Value::String(s) => s.to_str().map(|s| s.to_string()).unwrap_or_default(),
                other => values::to_json(lua, other).map(|j| j.to_string()).unwrap_or_default(),
            }).unwrap_or_default();
            let translator = world::create_internal_node(
                lua, ctx, "Translator", None,
                serde_json::Map::from_iter([
                    ("LocaleId".to_owned(), json!(locale)),
                    ("Name".to_owned(), json!("Instance")),
                    ("__LocalizationTable".to_owned(), json!(id)),
                ]),
            )?;
            out.push_back(translator);
        }
        ("Translator", "RobloxOnlyTranslate") => {
            out.push_back(Value::Boolean(false));
        }
        _ => return Err(expected(&class, kind)),
    }
    Ok(out)
}

macro_rules! localization_wrapper {
    ($name:ident, $kind:literal) => {
        fn $name(lua: &Lua, ctx: &WorldRef, id: &str, args: MultiValue) -> mlua::Result<MultiValue> {
            localization_method(lua, ctx, id, $kind, args)
        }
    };
}
localization_wrapper!(loc_translator, "GetTranslatorForPlayer");
localization_wrapper!(loc_corescript, "GetCorescriptLocalizations");
localization_wrapper!(loc_entries, "GetTableEntries");
localization_wrapper!(loc_loading, "GetIsLoadingInternalTranslations");
localization_wrapper!(loc_scrape, "StartTextScraper");
localization_wrapper!(loc_locale, "SetRobloxLocaleId");
localization_wrapper!(translator_roblox, "RobloxOnlyTranslate");
localization_wrapper!(loc_translator_async, "GetTranslatorForPlayerAsync");
localization_wrapper!(translator_translate, "Translate");
localization_wrapper!(translator_format, "FormatByKey");
localization_wrapper!(loc_translator_locale, "GetTranslatorForLocaleAsync");
localization_wrapper!(loctable_get_entries, "GetEntries");
localization_wrapper!(loctable_set_entries, "SetEntries");
localization_wrapper!(loctable_get_translator, "GetTranslator");
localization_wrapper!(loctable_setentryvalue, "SetEntryValue");
localization_wrapper!(loctable_removeentryvalue, "RemoveEntryValue");
localization_wrapper!(loctable_setentrykey, "SetEntryKey");
localization_wrapper!(loctable_setentrysource, "SetEntrySource");
localization_wrapper!(loctable_setentrycontext, "SetEntryContext");
localization_wrapper!(loctable_setentryexample, "SetEntryExample");
localization_wrapper!(loctable_removeentry, "RemoveEntry");
localization_wrapper!(loctable_removekey, "RemoveKey");
localization_wrapper!(loctable_removetargetlocale, "RemoveTargetLocale");

fn http_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    let values = collect_args(args);
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("HttpService") || !world.nodes.is_live(id) {
            return Err(expected("HttpService", method));
        }
    }
    let mut result = MultiValue::new();
    match method {
        "JSONEncode" => {
            if values.is_empty() {
                return Err(mlua::Error::RuntimeError("Argument 1 missing or nil".into()));
            }
            let mut out = String::new();
            let mut seen = Vec::new();
            roblox_json_encode(&values[0], &mut out, &mut seen)?;
            result.push_back(Value::String(lua.create_string(out)?));
        }
        "JSONDecode" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "JSONDecode expects one string".into(),
                ));
            }
            // Roblox accepts a number (coerced to text) and reports any parse
            // failure as "Can't parse JSON".
            let input = match &values[0] {
                Value::String(s) => s.clone(),
                v @ (Value::Number(_) | Value::Integer(_)) => lua
                    .coerce_string(v.clone())?
                    .ok_or_else(|| mlua::Error::RuntimeError("Can't parse JSON".into()))?,
                _ => return Err(mlua::Error::RuntimeError("Can't parse JSON".into())),
            };
            let decoded: Json = serde_json::from_slice(&input.as_bytes())
                .map_err(|_| mlua::Error::RuntimeError("Can't parse JSON".into()))?;
            result.push_back(values::from_json(lua, &decoded)?);
        }
        "GenerateGUID" => {
            if values.len() > 1 {
                return Err(mlua::Error::RuntimeError(
                    "GenerateGUID accepts at most one argument".into(),
                ));
            }
            let wrap = match values.first() {
                None | Some(Value::Nil) => true,
                Some(Value::Boolean(flag)) => *flag,
                Some(_) => {
                    return Err(mlua::Error::RuntimeError(
                        "GenerateGUID expects a boolean or nil".into(),
                    ))
                }
            };
            let mut bytes = [0u8; 16];
            rove_client_core::entropy::fill(&mut bytes).map_err(|_| {
                mlua::Error::RuntimeError("GenerateGUID could not read host entropy".into())
            })?;
            bytes[6] = (bytes[6] & 0x0f) | 0x40;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            let mut output = Vec::with_capacity(if wrap { 38 } else { 36 });
            if wrap {
                output.push(b'{');
            }
            for (index, &byte) in bytes.iter().enumerate() {
                if matches!(index, 4 | 6 | 8 | 10) {
                    output.push(b'-');
                }
                output.push(HEX[(byte >> 4) as usize]);
                output.push(HEX[(byte & 0x0f) as usize]);
            }
            if wrap {
                output.push(b'}');
            }
            result.push_back(Value::String(lua.create_string(output)?));
        }
        "UrlEncode" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "UrlEncode expects one string".into(),
                ));
            }
            // Roblox accepts numbers (as their text).
            let input = match &values[0] {
                Value::String(s) => s.clone(),
                v @ (Value::Number(_) | Value::Integer(_)) => lua
                    .coerce_string(v.clone())?
                    .ok_or_else(|| mlua::Error::RuntimeError("Argument 1 missing or nil".into()))?,
                _ => return Err(mlua::Error::RuntimeError("Argument 1 missing or nil".into())),
            };
            let bytes = input.as_bytes();
            if bytes.len() > MAX_URL_BYTES {
                return Err(mlua::Error::RuntimeError(
                    "UrlEncode input exceeds 1 MiB".into(),
                ));
            }
            let mut output = Vec::with_capacity(bytes.len() * 3);
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            for &byte in bytes.iter() {
                // Roblox escapes "~" too (only A-Z a-z 0-9 - _ . stay as-is).
                if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
                    output.push(byte);
                } else {
                    output.extend_from_slice(&[
                        b'%',
                        HEX[(byte >> 4) as usize],
                        HEX[(byte & 0x0f) as usize],
                    ]);
                }
            }
            result.push_back(Value::String(lua.create_string(output)?));
        }
        _ => return Err(expected("HttpService", method)),
    }
    Ok(result)
}

fn test_service(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if ctx.borrow().nodes.class_name(id) != Some("TestService") {
        return Err(expected("TestService", method));
    }
    if method != "Message" {
        return Err(expected("TestService", method));
    }
    let values = collect_args(args);
    let Some(Value::String(message)) = values.first() else {
        return Err(mlua::Error::RuntimeError(
            "TestService:Message expects a string".into(),
        ));
    };
    if values.len() > 3 {
        return Err(mlua::Error::RuntimeError(
            "TestService:Message accepts at most three arguments".into(),
        ));
    }
    if let Some(source) = values.get(1).filter(|v| !matches!(v, Value::Nil)) {
        if !world::instance_belongs_to(source, ctx) {
            return Err(mlua::Error::RuntimeError(
                "source belongs to a different world".into(),
            ));
        }
        let Some(source_id) = world::instance_id(source) else {
            return Err(mlua::Error::RuntimeError(
                "source must be an Instance".into(),
            ));
        };
        if !ctx.borrow().nodes.contains_key(&source_id) {
            return Err(mlua::Error::RuntimeError(
                "source belongs to a different world".into(),
            ));
        }
    }
    let seconds = match values.get(2) {
        None | Some(Value::Nil) => None,
        Some(Value::Number(value)) if value.is_finite() => Some(*value),
        Some(Value::Integer(value)) => Some(*value as f64),
        _ => {
            return Err(mlua::Error::RuntimeError(
                "timestamp must be a finite number".into(),
            ))
        }
    };
    let text = message.to_str()?.to_string();
    let rendered = format!("TestService: {text}\n");
    let mut world = ctx.borrow_mut();
    let events = world
        .effects
        .entry("test_output")
        .or_insert_with(|| Json::Array(Vec::new()));
    if let Json::Array(events) = events {
        let used: usize = events
            .iter()
            .filter_map(|event| event.get("text").and_then(Json::as_str))
            .map(str::len)
            .sum();
        if used < MAX_TEST_OUTPUT_BYTES {
            let remaining = MAX_TEST_OUTPUT_BYTES - used;
            let safe_end = rendered
                .char_indices()
                .take_while(|(index, _)| *index <= remaining)
                .map(|(index, _)| index)
                .last()
                .unwrap_or(0);
            let rendered = if rendered.len() > remaining {
                &rendered[..safe_end]
            } else {
                &rendered
            };
            events.push(json!({"kind":"message","text":rendered,"source":values.get(1).and_then(world::instance_id),"timestamp":seconds}));
        }
    }
    Ok(MultiValue::new())
}

/// HttpService:JSONEncode as Roblox writes it: JavaScript number text (no
/// "+" in exponents), NaN/inf and buffers as tagged objects, other userdata
/// as null, arrays when [1] is present, integer-truncated number keys.
fn roblox_json_encode(value: &Value, out: &mut String, seen: &mut Vec<*const std::ffi::c_void>) -> mlua::Result<()> {
    use std::fmt::Write as _;
    match value {
        Value::Nil => out.push_str("null"),
        Value::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Integer(i) => roblox_json_number(*i as f64, out),
        Value::Number(n) => roblox_json_number(*n, out),
        Value::String(s) => {
            let text = s.to_string_lossy();
            out.push_str(&serde_json::to_string(&text.to_string()).map_err(mlua::Error::external)?);
        }
        Value::Buffer(b) => {
            use base64::Engine as _;
            let bytes = b.to_vec();
            let _ = write!(
                out,
                "{{\"m\":null,\"t\":\"buffer\",\"base64\":\"{}\"}}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            );
        }
        Value::Table(t) => {
            let ptr = t.to_pointer();
            if seen.contains(&ptr) {
                return Err(mlua::Error::RuntimeError("tables cannot be cyclic".into()));
            }
            seen.push(ptr);
            let first: Value = t.raw_get(1)?;
            if !first.is_nil() {
                out.push('[');
                let n = t.raw_len();
                for i in 1..=n {
                    if i > 1 {
                        out.push(',');
                    }
                    roblox_json_encode(&t.raw_get::<Value>(i)?, out, seen)?;
                }
                out.push(']');
            } else {
                let mut entries: Vec<(String, Value)> = Vec::new();
                for pair in t.pairs::<Value, Value>() {
                    let (k, v) = pair?;
                    let key = match &k {
                        Value::String(s) => s.to_string_lossy().to_string(),
                        Value::Integer(i) => i.to_string(),
                        Value::Number(n) => format!("{}", n.trunc() as i64),
                        Value::Boolean(_) => {
                            return Err(mlua::Error::RuntimeError("Invalid table key type used".into()))
                        }
                        _ => continue,
                    };
                    entries.push((key, v));
                }
                if entries.is_empty() {
                    out.push_str("[]");
                } else {
                    entries.sort_by(|a, b| a.0.cmp(&b.0));
                    out.push('{');
                    for (i, (k, v)) in entries.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        out.push_str(&serde_json::to_string(k).map_err(mlua::Error::external)?);
                        out.push(':');
                        roblox_json_encode(v, out, seen)?;
                    }
                    out.push('}');
                }
            }
            seen.pop();
        }
        _ => out.push_str("null"),
    }
    Ok(())
}

/// A double as JavaScript's Number#toString writes it, without the "+" in
/// positive exponents ("1e22", "9223372036854776000", "0.000001", "1e-7").
fn roblox_json_number(x: f64, out: &mut String) {
    if x.is_nan() || x.is_infinite() {
        let v = if x.is_nan() { "nan" } else if x > 0. { "inf" } else { "-inf" };
        out.push_str(&format!("{{\"m\":null,\"t\":\"numeric\",\"v\":\"{v}\"}}"));
        return;
    }
    if x == 0. {
        out.push_str(if x.is_sign_negative() { "-0" } else { "0" });
        return;
    }
    if x < 0. {
        out.push('-');
    }
    // Shortest round-trip digits and decimal exponent n (value = 0.d1..dk * 10^n).
    let sci = format!("{:e}", x.abs());
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let k = digits.len() as i32;
    let n = exp.parse::<i32>().unwrap_or(0) + 1;
    if k <= n && n <= 21 {
        out.push_str(&digits);
        out.extend(std::iter::repeat('0').take((n - k) as usize));
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat('0').take((-n) as usize));
        out.push_str(&digits);
    } else {
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push_str(&(n - 1).to_string());
    }
}

fn run_state(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if ctx.borrow().nodes.class_name(id) != Some("RunService") {
        return Err(expected("RunService", method));
    }
    if !args.is_empty() {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} takes no arguments"
        )));
    }
    let name = match method {
        "IsClient" => "is_client",
        "IsServer" => "is_server",
        "IsStudio" => "is_studio",
        "IsEdit" => "is_edit",
        "IsRunMode" => "is_run_mode",
        "IsRunning" => "is_running",
        _ => return Err(expected("RunService", method)),
    };
    // This is the local client's own mode, never a claim about remote server
    // integrity or hidden game state.
    let value = match name {
        "is_client" | "is_running" => true,
        _ => false,
    };
    let mut out = MultiValue::new();
    out.push_back(Value::Boolean(value));
    Ok(out)
}


/// RunService helpers that describe the local client, not remote state.
fn run_info(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("RunService") || !world.nodes.is_live(id) {
            return Err(expected("RunService", method));
        }
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        // The local simulation always steps against the latest authoritative
        // world, so prediction status reports the authoritative tick.
        "GetPredictionStatus" => {
            ensure_enums(lua)?;
            out.push_back(Value::UserData(super::enums::enum_item(
                lua,
                "PredictionStatus",
                "Authoritative",
            )?));
        }
        "GetPhysicsStepId" => out.push_back(Value::Integer(
            ctx.borrow().sequence.min(i64::MAX as u64) as i64,
        )),
        "GetRobloxVersion" => {
            out.push_back(Value::String(lua.create_string(roblox_version(ctx))?));
        }
        "GetCoreScriptVersion" => {
            out.push_back(Value::String(lua.create_string("745")?));
        }
        "GetRobloxClientChannel" => {
            out.push_back(Value::String(lua.create_string("production")?));
        }
        "Get3dRenderingEnabled" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "Get3dRenderingEnabled takes no arguments".into(),
                ));
            }
            let enabled = with_run_service_state(lua, ctx, |state| state.rendering_3d_enabled);
            out.push_back(Value::Boolean(enabled));
        }
        "Set3dRenderingEnabled" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "Set3dRenderingEnabled expects one boolean".into(),
                ));
            }
            let Value::Boolean(enabled) = values[0] else {
                return Err(mlua::Error::RuntimeError(
                    "Set3dRenderingEnabled expects a boolean".into(),
                ));
            };
            with_run_service_state(lua, ctx, |state| {
                state.rendering_3d_enabled = enabled;
            });
        }
        "GetRobloxGuiFocused" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetRobloxGuiFocused takes no arguments".into(),
                ));
            }
            let focused = with_run_service_state(lua, ctx, |state| state.roblox_gui_focused);
            out.push_back(Value::Boolean(focused));
        }
        "SetRobloxGuiFocused" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "SetRobloxGuiFocused expects one boolean".into(),
                ));
            }
            let Value::Boolean(focused) = values[0] else {
                return Err(mlua::Error::RuntimeError(
                    "SetRobloxGuiFocused expects a boolean".into(),
                ));
            };
            let changed = with_run_service_state(lua, ctx, |state| {
                let changed = state.roblox_gui_focused != focused;
                state.roblox_gui_focused = focused;
                changed
            });
            if changed && lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
                super::signals::fire(
                    lua,
                    ctx,
                    id,
                    "RobloxGuiFocusedChanged",
                    MultiValue::from_vec(vec![Value::Boolean(focused)]),
                )?;
            }
        }
        "getThrottleFramerateEnabled" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "getThrottleFramerateEnabled takes no arguments".into(),
                ));
            }
            let enabled =
                with_run_service_state(lua, ctx, |state| state.throttle_framerate_enabled);
            out.push_back(Value::Boolean(enabled));
        }
        "setThrottleFramerateEnabled" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "setThrottleFramerateEnabled expects one boolean".into(),
                ));
            }
            let Value::Boolean(enabled) = values[0] else {
                return Err(mlua::Error::RuntimeError(
                    "setThrottleFramerateEnabled expects a boolean".into(),
                ));
            };
            with_run_service_state(lua, ctx, |state| {
                state.throttle_framerate_enabled = enabled;
            });
        }
        "IsResimulating" | "IsTeamTest" | "IsTeamCreateViewer" => {
            out.push_back(Value::Boolean(false))
        }
        "GetControlAndVariantRolloutFlags"
        | "GetRobloxClientIxpEnrolledExperiments" => {
            out.push_back(Value::Integer(0))
        }
        "GetTotalScriptPlusExecutionTime" => out.push_back(Value::Number(0.)),
        "SetPredictionMode" | "Pause" | "Run" | "Stop" | "Reset" => {}
        _ => return Err(expected("RunService", method)),
    }
    Ok(out)
}
macro_rules! run_info_wrapper {
    ($name:ident, $method:literal) => {
        fn $name(lua: &Lua, ctx: &WorldRef, id: &str, args: MultiValue) -> mlua::Result<MultiValue> {
            run_info(lua, ctx, id, $method, args)
        }
    };
}
run_info_wrapper!(run_prediction_status, "GetPredictionStatus");
run_info_wrapper!(run_physics_step, "GetPhysicsStepId");
run_info_wrapper!(run_version, "GetRobloxVersion");
run_info_wrapper!(run_core_version, "GetCoreScriptVersion");
run_info_wrapper!(run_channel, "GetRobloxClientChannel");
run_info_wrapper!(run_get_3d_rendering, "Get3dRenderingEnabled");
run_info_wrapper!(run_set_3d_rendering, "Set3dRenderingEnabled");
run_info_wrapper!(run_gui_focused, "GetRobloxGuiFocused");
run_info_wrapper!(run_set_gui_focused, "SetRobloxGuiFocused");
run_info_wrapper!(run_throttle, "getThrottleFramerateEnabled");
run_info_wrapper!(run_set_throttle, "setThrottleFramerateEnabled");
run_info_wrapper!(run_resimulating, "IsResimulating");
run_info_wrapper!(run_team_test, "IsTeamTest");
run_info_wrapper!(run_team_viewer, "IsTeamCreateViewer");
run_info_wrapper!(run_rollout, "GetControlAndVariantRolloutFlags");
run_info_wrapper!(run_ixp, "GetRobloxClientIxpEnrolledExperiments");
run_info_wrapper!(run_script_time, "GetTotalScriptPlusExecutionTime");
run_info_wrapper!(run_noop, "Pause");

fn run_bind_simulation(lua: &Lua, ctx: &WorldRef, id: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    run_bind(lua, ctx, id, "BindToSimulation", "PreSimulation", args)
}
fn run_bind_animation(lua: &Lua, ctx: &WorldRef, id: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    run_bind(lua, ctx, id, "BindToAnimation", "PreAnimation", args)
}
/// RunService:BindToSimulation / BindToAnimation(callback, frequency?, priority?):
/// calls `callback(deltaTime)` every simulation (or animation) step at the
/// requested Enum.StepFrequency and returns the RBXScriptConnection.
fn run_bind(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    event: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    use mlua::ObjectLike as _;
    let mut args = args.into_iter();
    let callback = match args.next() {
        Some(Value::Function(f)) => f,
        other => {
            let got = match &other {
                None | Some(Value::Nil) => "nil",
                Some(Value::Integer(_)) | Some(Value::Number(_)) => "number",
                Some(Value::UserData(_)) => "userdata",
                Some(v) => v.type_name(),
            };
            return Err(mlua::Error::RuntimeError(format!(
                "invalid argument #1 to '{method}' (function expected, got {got})"
            )));
        }
    };
    let hz = match args.next() {
        None | Some(Value::Nil) => 60.,
        Some(value) => {
            let item = match &value {
                Value::UserData(ud) => ud.get::<i64>("Value").ok(),
                Value::Integer(n) => Some(*n),
                Value::Number(n) => Some(*n as i64),
                _ => None,
            };
            match item {
                Some(0) => 60.,
                Some(1) => 30.,
                Some(2) => 15.,
                Some(3) => 10.,
                Some(4) => 5.,
                Some(5) => 1.,
                _ => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "invalid argument #2 to '{method}' (Enum.StepFrequency expected)"
                    )))
                }
            }
        }
    };
    let interval: f64 = 1. / hz;
    let pending = std::cell::Cell::new(0f64);
    let wrapper = lua.create_function(move |_, delta: Option<f64>| {
        let total = pending.get() + delta.unwrap_or(1. / 60.).max(0.);
        // A little slack so 60 Hz binds fire on every 60 Hz frame.
        if total + 1e-4 < interval {
            pending.set(total);
            return Ok(());
        }
        pending.set(0.);
        callback.call::<()>(total)
    })?;
    let Value::UserData(signal) = super::signals::signal(lua, ctx, id, event)? else {
        return Err(mlua::Error::RuntimeError(format!("{method} is unavailable")));
    };
    let connection: Value = signal.call_method("Connect", wrapper)?;
    Ok(MultiValue::from_vec(vec![connection]))
}

fn run_service_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("RunService") || !world.nodes.is_live(id) {
            return Ok(None);
        }
    }
    match key {
        "FrameNumber" => {
            if let Ok(val) = world::get_property(ctx, id, "FrameNumber") {
                return values::from_json(lua, &val).map(Some);
            }
            Ok(Some(Value::Integer(
                ctx.borrow().sequence.min(i64::MAX as u64) as i64,
            )))
        }
        "RunState" => {
            if let Ok(val) = world::get_property(ctx, id, "RunState") {
                return values::from_json(lua, &val).map(Some);
            }
            ensure_enums(lua)?;
            Ok(Some(Value::UserData(super::enums::enum_item(
                lua, "RunState", "Running",
            )?)))
        }
        "RobloxGuiFocusedChanged" => Ok(Some(super::signals::signal(
            lua,
            ctx,
            id,
            "RobloxGuiFocusedChanged",
        )?)),
        _ => Ok(None),
    }
}

fn run_service_readonly_setter(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    _value: Value,
) -> mlua::Result<bool> {
    if ctx.borrow().nodes.class_name(id) == Some("RunService") {
        return Err(mlua::Error::RuntimeError(format!(
            "property '{key}' is read-only"
        )));
    }
    Ok(false)
}

fn core_gui_type_arg(lua: &Lua, value: &Value) -> mlua::Result<String> {
    ensure_enums(lua)?;
    let Value::UserData(item) = value else {
        return Err(mlua::Error::RuntimeError(
            "expected Enum.CoreGuiType".into(),
        ));
    };
    if !super::enums::enum_item_matches(item, "CoreGuiType")? {
        return Err(mlua::Error::RuntimeError(
            "expected Enum.CoreGuiType".into(),
        ));
    }
    super::enums::enum_item_name(item)
}

fn core_key_arg(value: &Value, method: &str) -> mlua::Result<String> {
    let Value::String(raw) = value else {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} expects a parameterName string"
        )));
    };
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_CORE_KEY_BYTES || bytes.contains(&0) {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} parameterName must be non-empty UTF-8 up to {MAX_CORE_KEY_BYTES} bytes without NUL"
        )));
    }
    Ok(raw.to_str()?.to_string())
}

fn validate_bounded_table_string(
    table: &mlua::Table,
    field: &str,
    max_bytes: usize,
    required: bool,
) -> mlua::Result<()> {
    match table.raw_get::<Value>(field)? {
        Value::Nil if !required => Ok(()),
        Value::String(text) => {
            let bytes = text.as_bytes();
            if bytes.len() > max_bytes || bytes.contains(&0) {
                return Err(mlua::Error::RuntimeError(format!(
                    "{field} must be valid UTF-8 up to {max_bytes} bytes without NUL"
                )));
            }
            let _ = text.to_str()?;
            Ok(())
        }
        _ => Err(mlua::Error::RuntimeError(format!(
            "{field} must be a string"
        ))),
    }
}

fn starter_gui_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("StarterGui") || !world.nodes.is_live(id) {
            return Err(expected("StarterGui", method));
        }
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "SetCoreGuiEnabled" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(
                    "SetCoreGuiEnabled expects coreGuiType and enabled".into(),
                ));
            }
            let item_name = core_gui_type_arg(lua, &values[0])?;
            let Value::Boolean(enabled) = values[1] else {
                return Err(mlua::Error::RuntimeError(
                    "SetCoreGuiEnabled expects a boolean enabled flag".into(),
                ));
            };
            let changed_items = with_starter_gui_state(lua, ctx, |state| {
                let mut changed = Vec::new();
                if item_name == "All" {
                    for &known in CORE_GUI_ALL_KNOWN_TYPES {
                        let previous = state
                            .core_gui_enabled
                            .insert(known.to_owned(), enabled)
                            .unwrap_or(true);
                        if previous != enabled && CORE_GUI_INDIVIDUAL_TYPES.contains(&known) {
                            changed.push(known.to_owned());
                        }
                    }
                } else {
                    let previous = state
                        .core_gui_enabled
                        .insert(item_name.clone(), enabled)
                        .unwrap_or(true);
                    if previous != enabled {
                        changed.push(item_name);
                    }
                }
                changed
            });
            if !changed_items.is_empty()
                && lua.app_data_ref::<super::signals::SignalHubRef>().is_some()
            {
                ensure_enums(lua)?;
                for changed in changed_items {
                    let item = super::enums::enum_item(lua, "CoreGuiType", &changed)?;
                    super::signals::fire(
                        lua,
                        ctx,
                        id,
                        "CoreGuiChangedSignal",
                        MultiValue::from_vec(vec![Value::UserData(item), Value::Boolean(enabled)]),
                    )?;
                }
            }
        }
        "GetCoreGuiEnabled" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "GetCoreGuiEnabled expects one CoreGuiType".into(),
                ));
            }
            let item_name = core_gui_type_arg(lua, &values[0])?;
            let enabled = with_starter_gui_state(lua, ctx, |state| {
                if item_name == "All" {
                    CORE_GUI_INDIVIDUAL_TYPES.iter().all(|&name| {
                        state.core_gui_enabled.get(name).copied().unwrap_or(true)
                    })
                } else {
                    state
                        .core_gui_enabled
                        .get(&item_name)
                        .copied()
                        .unwrap_or(true)
                }
            });
            out.push_back(Value::Boolean(enabled));
        }
        "SetCore" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(
                    "SetCore expects parameterName and value".into(),
                ));
            }
            let key = core_key_arg(&values[0], "SetCore")?;
            let value = &values[1];
            match key.as_str() {
                "TopbarEnabled" => {
                    let Value::Boolean(enabled) = value else {
                        return Err(mlua::Error::RuntimeError(
                            "SetCore TopbarEnabled expects a boolean".into(),
                        ));
                    };
                    with_starter_gui_state(lua, ctx, |state| state.topbar_enabled = *enabled);
                }
                "DevConsoleVisible" => {
                    let Value::Boolean(visible) = value else {
                        return Err(mlua::Error::RuntimeError(
                            "SetCore DevConsoleVisible expects a boolean".into(),
                        ));
                    };
                    with_starter_gui_state(lua, ctx, |state| state.dev_console_visible = *visible);
                }
                "ChatActive" => {
                    let Value::Boolean(active) = value else {
                        return Err(mlua::Error::RuntimeError(
                            "SetCore ChatActive expects a boolean".into(),
                        ));
                    };
                    with_starter_gui_state(lua, ctx, |state| state.chat_active = *active);
                }
                "AvatarContextMenuEnabled" => {
                    let Value::Boolean(enabled) = value else {
                        return Err(mlua::Error::RuntimeError(
                            "SetCore AvatarContextMenuEnabled expects a boolean".into(),
                        ));
                    };
                    with_starter_gui_state(lua, ctx, |state| {
                        state.avatar_context_menu_enabled = *enabled
                    });
                }
                "ChatBarDisabled" => {
                    let Value::Boolean(disabled) = value else {
                        return Err(mlua::Error::RuntimeError(
                            "SetCore ChatBarDisabled expects a boolean".into(),
                        ));
                    };
                    with_starter_gui_state(lua, ctx, |state| state.chat_bar_disabled = *disabled);
                }
                "PointsNotificationsActive" => {
                    let Value::Boolean(active) = value else {
                        return Err(mlua::Error::RuntimeError(
                            "SetCore PointsNotificationsActive expects a boolean".into(),
                        ));
                    };
                    with_starter_gui_state(lua, ctx, |state| {
                        state.points_notifications_active = *active
                    });
                }
                "BadgesNotificationsActive" => {
                    let Value::Boolean(active) = value else {
                        return Err(mlua::Error::RuntimeError(
                            "SetCore BadgesNotificationsActive expects a boolean".into(),
                        ));
                    };
                    with_starter_gui_state(lua, ctx, |state| {
                        state.badges_notifications_active = *active
                    });
                }
                "ResetButtonCallback" => match value {
                    Value::Boolean(enabled) => {
                        with_starter_gui_state(lua, ctx, |state| {
                            state.reset_button_callback = ResetCallbackState::Enabled(*enabled);
                        });
                    }
                    other => {
                        let Some(bindable_id) = world::instance_id(other) else {
                            return Err(mlua::Error::RuntimeError(
                                "SetCore ResetButtonCallback expects false, true, or a BindableEvent"
                                    .into(),
                            ));
                        };
                        if !world::instance_belongs_to(other, ctx)
                            || !ctx.borrow().nodes.contains_key(&bindable_id)
                        {
                            return Err(mlua::Error::RuntimeError(
                                "ResetButtonCallback BindableEvent belongs to a different world"
                                    .into(),
                            ));
                        }
                        let is_live_bindable = {
                            let world = ctx.borrow();
                            world.nodes.class_name(&bindable_id) == Some("BindableEvent")
                                && world.nodes.is_live(&bindable_id)
                        };
                        if !is_live_bindable {
                            return Err(mlua::Error::RuntimeError(
                                "SetCore ResetButtonCallback expects false, true, or a live BindableEvent"
                                    .into(),
                            ));
                        }
                        with_starter_gui_state(lua, ctx, |state| {
                            state.reset_button_callback = ResetCallbackState::Bindable(bindable_id);
                        });
                    }
                },
                "SendNotification" => {
                    let Value::Table(table) = value else {
                        return Err(mlua::Error::RuntimeError(
                            "SetCore SendNotification expects a table".into(),
                        ));
                    };
                    validate_bounded_table_string(
                        table,
                        "Title",
                        MAX_NOTIFICATION_TITLE_BYTES,
                        true,
                    )?;
                    validate_bounded_table_string(
                        table,
                        "Text",
                        MAX_NOTIFICATION_TEXT_BYTES,
                        true,
                    )?;
                    validate_bounded_table_string(
                        table,
                        "Icon",
                        MAX_NOTIFICATION_TITLE_BYTES,
                        false,
                    )?;
                    validate_bounded_table_string(table, "Button1", MAX_CORE_KEY_BYTES, false)?;
                    validate_bounded_table_string(table, "Button2", MAX_CORE_KEY_BYTES, false)?;
                    match table.raw_get::<Value>("Duration")? {
                        Value::Nil => {}
                        Value::Integer(secs) if secs > 0 => {}
                        Value::Number(secs) if secs.is_finite() && secs > 0.0 => {}
                        _ => {
                            return Err(mlua::Error::RuntimeError(
                                "SendNotification Duration must be a positive finite number".into(),
                            ))
                        }
                    }
                    match table.raw_get::<Value>("Callback")? {
                        Value::Nil => {}
                        callback => {
                            let Some(cb_id) = world::instance_id(&callback) else {
                                return Err(mlua::Error::RuntimeError(
                                    "SendNotification Callback must be a BindableFunction".into(),
                                ));
                            };
                            if !world::instance_belongs_to(&callback, ctx) || {
                                let world = ctx.borrow();
                                world.nodes.class_name(&cb_id) != Some("BindableFunction")
                                    || !world.nodes.is_live(&cb_id)
                            } {
                                return Err(mlua::Error::RuntimeError(
                                    "SendNotification Callback must be a live BindableFunction in this world".into(),
                                ));
                            }
                        }
                    }
                }
                "ChatMakeSystemMessage" => {
                    let Value::Table(table) = value else {
                        return Err(mlua::Error::RuntimeError(
                            "SetCore ChatMakeSystemMessage expects a table".into(),
                        ));
                    };
                    validate_bounded_table_string(
                        table,
                        "Text",
                        MAX_NOTIFICATION_TEXT_BYTES,
                        true,
                    )?;
                }
                "VRLaserPointerMode" => {
                    let mode = match value {
                        Value::Integer(mode) => *mode,
                        Value::Number(mode) if mode.is_finite() && mode.fract() == 0.0 => {
                            *mode as i64
                        }
                        Value::String(text) => match text.to_str()?.as_ref() {
                            "Disabled" => 0,
                            "Pointer" => 1,
                            "DualPointer" => 2,
                            _ => {
                                return Err(mlua::Error::RuntimeError(
                                    "invalid VRLaserPointerMode".into(),
                                ))
                            }
                        },
                        _ => {
                            return Err(mlua::Error::RuntimeError(
                                "invalid VRLaserPointerMode".into(),
                            ))
                        }
                    };
                    with_starter_gui_state(lua, ctx, |state| state.vr_laser_pointer_mode = mode);
                }
                _ => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "SetCore: {key} has not been registered by the CoreScripts"
                    )))
                }
            }
        }
        "GetCore" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "GetCore expects one parameterName string".into(),
                ));
            }
            let key = core_key_arg(&values[0], "GetCore")?;
            match key.as_str() {
                "TopbarEnabled" => out.push_back(Value::Boolean(with_starter_gui_state(
                    lua,
                    ctx,
                    |state| state.topbar_enabled,
                ))),
                "DevConsoleVisible" => out.push_back(Value::Boolean(with_starter_gui_state(
                    lua,
                    ctx,
                    |state| state.dev_console_visible,
                ))),
                "ChatActive" => out.push_back(Value::Boolean(with_starter_gui_state(
                    lua,
                    ctx,
                    |state| state.chat_active,
                ))),
                "AvatarContextMenuEnabled" => out.push_back(Value::Boolean(
                    with_starter_gui_state(lua, ctx, |state| state.avatar_context_menu_enabled),
                )),
                "ChatBarDisabled" => out.push_back(Value::Boolean(with_starter_gui_state(
                    lua,
                    ctx,
                    |state| state.chat_bar_disabled,
                ))),
                "PointsNotificationsActive" => out.push_back(Value::Boolean(
                    with_starter_gui_state(lua, ctx, |state| state.points_notifications_active),
                )),
                "BadgesNotificationsActive" => out.push_back(Value::Boolean(
                    with_starter_gui_state(lua, ctx, |state| state.badges_notifications_active),
                )),
                "ResetButtonCallback" => {
                    let callback = with_starter_gui_state(lua, ctx, |state| {
                        state.reset_button_callback.clone()
                    });
                    match callback {
                        ResetCallbackState::Enabled(enabled) => {
                            out.push_back(Value::Boolean(enabled));
                        }
                        ResetCallbackState::Bindable(bindable_id) => {
                            if ctx.borrow().nodes.contains_key(&bindable_id) {
                                out.push_back(world::instance(lua, ctx, &bindable_id)?);
                            } else {
                                out.push_back(Value::Boolean(false));
                            }
                        }
                    }
                }
                // CoreScripts' FriendingUtility registers these on every client: one
                // BindableEvent each, kept for the session (it fires them from
                // LocalPlayer.FriendStatusChanged).
                "PlayerFriendedEvent" | "PlayerUnfriendedEvent" => {
                    let slot = format!("rove.getcore.{key}");
                    let event = match lua.named_registry_value::<Value>(&slot)? {
                        Value::Nil => {
                            let event = world::create_instance(lua, ctx, "BindableEvent", None)?;
                            lua.set_named_registry_value(&slot, event.clone())?;
                            event
                        }
                        event => event,
                    };
                    out.push_back(event);
                }
                // BlockPlayerPrompt's list of the user's blocked ids: none here.
                "GetBlockedUserIds" => out.push_back(Value::Table(lua.create_table()?)),
                _ => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "GetCore: {key} has not been registered by the CoreScripts"
                    )))
                }
            }
        }
        _ => return Err(expected("StarterGui", method)),
    }
    Ok(out)
}

fn starter_gui_signal_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    _key: &str,
) -> mlua::Result<Option<Value>> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("StarterGui") || !world.nodes.is_live(id) {
            return Ok(None);
        }
    }
    Ok(Some(super::signals::signal(
        lua,
        ctx,
        id,
        "CoreGuiChangedSignal",
    )?))
}

fn ensure_local_service_node(ctx: &WorldRef, class: &str) -> Option<String> {
    let mut world = ctx.borrow_mut();
    if let Some(id) = world.services.get(class).cloned() {
        if world.nodes.class_name(&id) == Some(class) && world.nodes.is_live(&id) {
            return Some(id);
        }
    }
    if let Some(existing) = world.nodes.first_live_id_of_class(class) {
        world.services.insert(class.to_owned(), existing.clone());
        return Some(existing);
    }
    let game_id = world.nodes.first_live_id_of_class("DataModel")?;
    let id = format!("local:service:{class}");
    let properties = serde_json::Map::from_iter([("Archivable".to_owned(), json!(true))]);
    let node = world::Node {
        id: id.clone(),
        class_name: class.to_owned(),
        name: world::service_default_name(class).to_owned(),
        parent: Some(game_id),
        destroyed: false,
        server_owned: false,
        received_creation_complete: false,
        attributes_known: true,
        collection_tags_known: true,
        projected: None,
        data: world::NodeData {
            properties: properties.into(),
            ..Default::default()
        }
        .pack(),
    };
    world.nodes.insert(id.clone(), node);
    world.services.insert(class.to_owned(), id.clone());
    Some(id)
}

fn local_service_member_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    if !matches!(
        key,
        "StarterGui"
            | "LogService"
            | "PolicyService"
            | "UserService"
            | "Selection"
            | "TeleportService"
    ) {
        return Ok(None);
    }
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("DataModel") || !world.nodes.is_live(id) {
            return Ok(None);
        }
    }
    match ensure_local_service_node(ctx, key) {
        Some(service_id) => world::instance(lua, ctx, &service_id).map(Some),
        None => Ok(None),
    }
}

fn unix_timestamp_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn bounded_log_bytes(raw: &[u8]) -> Vec<u8> {
    if raw.len() <= MAX_LOG_HISTORY_BYTES {
        return raw.to_vec();
    }
    if let Ok(text) = std::str::from_utf8(raw) {
        let mut end = MAX_LOG_HISTORY_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return raw[..end].to_vec();
    }
    raw[..MAX_LOG_HISTORY_BYTES].to_vec()
}

fn push_log_entry(state: &mut LogServiceState, raw: &[u8], message_type: &'static str, timestamp: f64) {
    let message = bounded_log_bytes(raw);
    let msg_len = message.len();
    while state.entries.len() >= MAX_LOG_HISTORY_ENTRIES
        || (state.total_bytes.saturating_add(msg_len) > MAX_LOG_HISTORY_BYTES
            && !state.entries.is_empty())
    {
        if let Some(evicted) = state.entries.pop_front() {
            state.total_bytes = state.total_bytes.saturating_sub(evicted.message.len());
        } else {
            break;
        }
    }
    state.total_bytes = state.total_bytes.saturating_add(msg_len);
    state.entries.push_back(LogEntry {
        message,
        message_type,
        timestamp,
    });
}

fn canonical_message_type(value: &Value) -> &'static str {
    if let Value::UserData(item) = value {
        if super::enums::enum_item_matches(item, "MessageType").unwrap_or(false) {
            if let Ok(name) = super::enums::enum_item_name(item) {
                return match name.as_str() {
                    "MessageInfo" => "MessageInfo",
                    "MessageWarning" => "MessageWarning",
                    "MessageError" => "MessageError",
                    _ => "MessageOutput",
                };
            }
        }
    }
    "MessageOutput"
}

fn ensure_log_listener(lua: &Lua, ctx: &WorldRef) -> mlua::Result<Option<String>> {
    let Some(log_id) = ensure_local_service_node(ctx, "LogService") else {
        return Ok(None);
    };
    if lua.app_data_ref::<super::signals::SignalHubRef>().is_none()
        || lua.app_data_ref::<super::scheduler::SchedulerRef>().is_none()
    {
        return Ok(Some(log_id));
    }
    let previous = with_log_service_state(lua, ctx, |state| state.attached_id.clone());
    if previous.as_deref() == Some(log_id.as_str())
        && super::signals::owned_status(lua, ctx, &log_id, "MessageOut", LOG_LISTENER_OWNER)?
            .is_some_and(|(connected, _)| connected)
    {
        return Ok(Some(log_id));
    }
    if let Some(old_id) = previous {
        let _ = super::signals::disconnect_owned(lua, ctx, &old_id, "MessageOut", LOG_LISTENER_OWNER);
    }
    let weak = Rc::downgrade(ctx);
    let callback = lua.create_function(move |lua, (message, kind): (Value, Value)| {
        let Some(ctx) = weak.upgrade() else {
            return Ok(());
        };
        let bytes = match &message {
            Value::String(s) => s.as_bytes().to_vec(),
            Value::Nil => Vec::new(),
            other => {
                let stringify: mlua::Function = lua.globals().get("tostring")?;
                let rendered = stringify.call::<mlua::LuaString>(other.clone())?;
                rendered.as_bytes().to_vec()
            }
        };
        let msg_type = canonical_message_type(&kind);
        let ts = unix_timestamp_secs();
        with_log_service_state(lua, &ctx, |state| {
            if state.skip_owned_deliveries > 0 {
                state.skip_owned_deliveries -= 1;
                return;
            }
            push_log_entry(state, &bytes, msg_type, ts);
        });
        Ok(())
    })?;
    super::signals::connect_owned(
        lua,
        ctx,
        &log_id,
        "MessageOut",
        callback,
        LOG_LISTENER_OWNER,
        false,
    )?;
    with_log_service_state(lua, ctx, |state| {
        state.attached_id = Some(log_id.clone());
    });
    Ok(Some(log_id))
}

fn log_service_signal_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    _key: &str,
) -> mlua::Result<Option<Value>> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("LogService") || !world.nodes.is_live(id) {
            return Ok(None);
        }
    }
    let _ = ensure_log_listener(lua, ctx)?;
    Ok(Some(super::signals::signal(lua, ctx, id, "MessageOut")?))
}

fn log_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("LogService") || !world.nodes.is_live(id) {
            return Err(expected("LogService", method));
        }
    }
    if !args.is_empty() {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} takes no arguments"
        )));
    }
    let _ = ensure_log_listener(lua, ctx)?;
    let mut out = MultiValue::new();
    match method {
        "GetLogHistory" => {
            ensure_enums(lua)?;
            let snapshot: Vec<(Vec<u8>, &'static str, f64)> =
                with_log_service_state(lua, ctx, |state| {
                    state
                        .entries
                        .iter()
                        .map(|entry| (entry.message.clone(), entry.message_type, entry.timestamp))
                        .collect()
                });
            let table = lua.create_table_with_capacity(snapshot.len(), 0)?;
            for (index, (msg, msg_type, timestamp)) in snapshot.into_iter().enumerate() {
                let row = lua.create_table_with_capacity(0, 3)?;
                row.raw_set("message", lua.create_string(&msg)?)?;
                row.raw_set(
                    "messageType",
                    super::enums::enum_item(lua, "MessageType", msg_type)?,
                )?;
                row.raw_set("timestamp", timestamp)?;
                table.raw_set(index + 1, row)?;
            }
            out.push_back(Value::Table(table));
        }
        "ClearOutput" => {
            with_log_service_state(lua, ctx, |state| {
                state.entries.clear();
                if state.entries.capacity() > 32 {
                    state.entries.shrink_to(32);
                }
                state.total_bytes = 0;
            });
        }
        _ => return Err(expected("LogService", method)),
    }
    Ok(out)
}

fn policy_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("PolicyService") || !world.nodes.is_live(id) {
            return Err(expected("PolicyService", method));
        }
    }
    if method != "GetPolicyInfoForPlayerAsync" {
        return Err(expected("PolicyService", method));
    }
    let values = collect_args(args);
    if values.len() != 1 {
        return Err(mlua::Error::RuntimeError(
            "GetPolicyInfoForPlayerAsync expects one Player".into(),
        ));
    }
    let target = &values[0];
    let Some(player_id) = world::instance_id(target) else {
        return Err(mlua::Error::RuntimeError(
            "GetPolicyInfoForPlayerAsync expects a Player Instance".into(),
        ));
    };
    if !world::instance_belongs_to(target, ctx) || !ctx.borrow().nodes.contains_key(&player_id) {
        return Err(mlua::Error::RuntimeError(
            "player belongs to a different world".into(),
        ));
    }
    if !world::is_a(ctx, &player_id, "Player") {
        return Err(mlua::Error::RuntimeError(
            "GetPolicyInfoForPlayerAsync expects a Player".into(),
        ));
    }
    if !ctx.borrow().nodes.is_live(&player_id) {
        return Err(mlua::Error::RuntimeError("Player is destroyed".into()));
    }
    let info = lua.create_table_with_capacity(0, 5)?;
    info.raw_set("AreAdsAllowed", false)?;
    info.raw_set("ArePaidRandomItemsRestricted", false)?;
    info.raw_set("AllowedExternalLinkReferences", lua.create_table()?)?;
    info.raw_set("IsPaidItemTradingAllowed", true)?;
    info.raw_set("IsSubjectToChinaPolicies", false)?;
    Ok(MultiValue::from_vec(vec![Value::Table(info)]))
}

fn user_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("UserService") || !world.nodes.is_live(id) {
            return Err(expected("UserService", method));
        }
    }
    if method != "GetUserInfosByUserIdsAsync" {
        return Err(expected("UserService", method));
    }
    let values = collect_args(args);
    if values.len() != 1 {
        return Err(mlua::Error::RuntimeError(
            "GetUserInfosByUserIdsAsync expects one table argument".into(),
        ));
    }
    let Value::Table(user_ids_table) = &values[0] else {
        return Err(mlua::Error::RuntimeError(
            "GetUserInfosByUserIdsAsync expects an array table of userIds".into(),
        ));
    };
    let mut pair_count = 0usize;
    for pair in user_ids_table.pairs::<Value, Value>() {
        let (k, _) = pair?;
        pair_count += 1;
        if pair_count > MAX_USER_INFO_IDS {
            return Err(mlua::Error::RuntimeError(
                "GetUserInfosByUserIdsAsync accepts at most 200 userIds".into(),
            ));
        }
        let valid_index = match k {
            Value::Integer(idx) => idx >= 1,
            Value::Number(idx) => idx.is_finite() && idx >= 1.0 && idx.fract() == 0.0,
            _ => false,
        };
        if !valid_index {
            return Err(mlua::Error::RuntimeError(
                "userIds must be a 1-indexed array of non-negative integers".into(),
            ));
        }
    }
    let mut requested = Vec::with_capacity(pair_count);
    let mut seen_ids = HashSet::with_capacity(pair_count);
    for idx in 1..=pair_count {
        let raw_val: Value = user_ids_table.raw_get(idx)?;
        let uid = match raw_val {
            Value::Integer(n) if n >= 0 => n,
            Value::Number(n)
                if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= (i64::MAX as f64) =>
            {
                n as i64
            }
            _ => {
                return Err(mlua::Error::RuntimeError(
                    "userIds must contain non-negative integers".into(),
                ))
            }
        };
        if seen_ids.insert(uid) {
            requested.push(uid);
        }
    }

    let mut known_players: HashMap<i64, (String, String, bool)> = HashMap::new();
    let players_service = {
        let world = ctx.borrow();
        world
            .services
            .get("Players")
            .filter(|pid| {
                world.nodes.class_name(pid) == Some("Players") && world.nodes.is_live(pid)
            })
            .cloned()
            .or_else(|| world.nodes.first_live_id_of_class("Players"))
    };
    if let Some(players_id) = players_service {
        for child in world::children(ctx, &players_id) {
            let username = {
                let world = ctx.borrow();
                if world.nodes.class_name(&child) != Some("Player") || !world.nodes.is_live(&child)
                {
                    continue;
                }
                world
                    .nodes
                    .header_name(&child)
                    .map(std::borrow::Cow::into_owned)
                    .unwrap_or_default()
            };
            let Some(uid) = world::get_property(ctx, &child, "UserId")
                .ok()
                .and_then(|v| {
                    v.as_i64().or_else(|| {
                        v.as_f64()
                            .filter(|n| n.is_finite() && *n >= 0.0 && n.fract() == 0.0)
                            .map(|n| n as i64)
                    })
                })
                .filter(|uid| *uid >= 0)
            else {
                continue;
            };
            let display_name = world::get_property(ctx, &child, "DisplayName")
                .ok()
                .and_then(|v| v.as_str().filter(|s| !s.is_empty()).map(ToOwned::to_owned))
                .unwrap_or_else(|| username.clone());
            let verified = world::get_property(ctx, &child, "HasVerifiedBadge")
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            known_players
                .entry(uid)
                .or_insert((username, display_name, verified));
        }
    }

    let result = lua.create_table()?;
    let mut out_idx = 0usize;
    for uid in requested {
        if let Some((username, display_name, has_verified_badge)) = known_players.get(&uid) {
            out_idx += 1;
            let entry = lua.create_table_with_capacity(0, 4)?;
            entry.raw_set("Id", uid)?;
            entry.raw_set("Username", username.as_str())?;
            entry.raw_set("DisplayName", display_name.as_str())?;
            entry.raw_set("HasVerifiedBadge", *has_verified_badge)?;
            result.raw_set(out_idx, entry)?;
        }
    }
    Ok(MultiValue::from_vec(vec![Value::Table(result)]))
}

fn gui_service_is_live(ctx: &WorldRef, id: &str) -> bool {
    let world = ctx.borrow();
    world.nodes.class_name(id) == Some("GuiService") && world.nodes.is_live(id)
}

fn gui_service_menu_is_open(lua: &Lua, ctx: &WorldRef, id: &str) -> mlua::Result<Option<Value>> {
    if !gui_service_is_live(ctx, id) {
        return Ok(None);
    }
    Ok(Some(Value::Boolean(with_gui_service_state(
        lua,
        ctx,
        |state| state.menu_is_open,
    ))))
}

fn gui_service_preferred_transparency(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
) -> mlua::Result<Option<Value>> {
    if !gui_service_is_live(ctx, id) {
        return Ok(None);
    }
    if let Ok(val) = world::get_property(ctx, id, "PreferredTransparency") {
        if let Some(num) = val.as_f64().filter(|n| n.is_finite()) {
            return Ok(Some(Value::Number(num)));
        }
    }
    Ok(Some(Value::Number(with_gui_service_state(
        lua,
        ctx,
        |state| state.preferred_transparency,
    ))))
}

fn gui_service_reduced_motion(lua: &Lua, ctx: &WorldRef, id: &str) -> mlua::Result<Option<Value>> {
    if !gui_service_is_live(ctx, id) {
        return Ok(None);
    }
    if let Ok(val) = world::get_property(ctx, id, "ReducedMotionEnabled") {
        if let Some(flag) = val.as_bool() {
            return Ok(Some(Value::Boolean(flag)));
        }
    }
    Ok(Some(Value::Boolean(with_gui_service_state(
        lua,
        ctx,
        |state| state.reduced_motion_enabled,
    ))))
}

fn gui_service_auto_select(lua: &Lua, ctx: &WorldRef, id: &str) -> mlua::Result<Option<Value>> {
    if !gui_service_is_live(ctx, id) {
        return Ok(None);
    }
    Ok(Some(Value::Boolean(with_gui_service_state(
        lua,
        ctx,
        |state| state.auto_select_gui_enabled,
    ))))
}

fn gui_service_navigation_enabled(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
) -> mlua::Result<Option<Value>> {
    if !gui_service_is_live(ctx, id) {
        return Ok(None);
    }
    Ok(Some(Value::Boolean(with_gui_service_state(
        lua,
        ctx,
        |state| state.gui_navigation_enabled,
    ))))
}

fn gui_service_selected_object(lua: &Lua, ctx: &WorldRef, id: &str) -> mlua::Result<Option<Value>> {
    if !gui_service_is_live(ctx, id) {
        return Ok(None);
    }
    let selected = with_gui_service_state(lua, ctx, |state| state.selected_object.clone());
    if let Some(sel_id) = selected {
        if ctx.borrow().nodes.is_live(&sel_id) {
            return world::instance(lua, ctx, &sel_id).map(Some);
        }
        with_gui_service_state(lua, ctx, |state| {
            state.selected_object = None;
        });
    }
    Ok(Some(Value::Nil))
}

fn gui_service_menu_opened_signal(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
) -> mlua::Result<Option<Value>> {
    if !gui_service_is_live(ctx, id) {
        return Ok(None);
    }
    super::signals::signal(lua, ctx, id, "MenuOpened").map(Some)
}

fn gui_service_menu_closed_signal(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
) -> mlua::Result<Option<Value>> {
    if !gui_service_is_live(ctx, id) {
        return Ok(None);
    }
    super::signals::signal(lua, ctx, id, "MenuClosed").map(Some)
}

fn gui_service_setter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    value: Value,
) -> mlua::Result<bool> {
    if ctx.borrow().nodes.class_name(id) != Some("GuiService") {
        return Ok(false);
    }
    match key {
        "MenuIsOpen" | "PreferredTransparency" | "ReducedMotionEnabled" => {
            Err(mlua::Error::RuntimeError(format!(
                "property '{key}' is read-only"
            )))
        }
        "AutoSelectGuiEnabled" => {
            let Value::Boolean(enabled) = value else {
                return Err(mlua::Error::RuntimeError(
                    "AutoSelectGuiEnabled must be a boolean".into(),
                ));
            };
            let changed = with_gui_service_state(lua, ctx, |state| {
                let changed = state.auto_select_gui_enabled != enabled;
                state.auto_select_gui_enabled = enabled;
                changed
            });
            if changed && lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
                world::emit_property_changed_direct(lua, ctx, id, "AutoSelectGuiEnabled")?;
            }
            Ok(true)
        }
        "GuiNavigationEnabled" => {
            let Value::Boolean(enabled) = value else {
                return Err(mlua::Error::RuntimeError(
                    "GuiNavigationEnabled must be a boolean".into(),
                ));
            };
            let changed = with_gui_service_state(lua, ctx, |state| {
                let changed = state.gui_navigation_enabled != enabled;
                state.gui_navigation_enabled = enabled;
                changed
            });
            if changed && lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
                world::emit_property_changed_direct(lua, ctx, id, "GuiNavigationEnabled")?;
            }
            Ok(true)
        }
        "SelectedObject" => {
            let next = match &value {
                Value::Nil => None,
                other => {
                    let Some(target_id) = world::instance_id(other) else {
                        return Err(mlua::Error::RuntimeError(
                            "SelectedObject must be a GuiObject or nil".into(),
                        ));
                    };
                    if !world::instance_belongs_to(other, ctx)
                        || !ctx.borrow().nodes.contains_key(&target_id)
                    {
                        return Err(mlua::Error::RuntimeError(
                            "SelectedObject belongs to a different world".into(),
                        ));
                    }
                    if !ctx.borrow().nodes.is_live(&target_id)
                        || !world::is_a(ctx, &target_id, "GuiObject")
                    {
                        return Err(mlua::Error::RuntimeError(
                            "SelectedObject must be a live GuiObject or nil".into(),
                        ));
                    }
                    Some(target_id)
                }
            };
            let changed = with_gui_service_state(lua, ctx, |state| {
                let changed = state.selected_object != next;
                state.selected_object = next;
                changed
            });
            if changed && lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
                world::emit_property_changed_direct(lua, ctx, id, "SelectedObject")?;
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn gui_service_set_menu_is_open(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !gui_service_is_live(ctx, id) {
        return Err(expected("GuiService", "SetMenuIsOpen"));
    }
    let values = collect_args(args);
    if values.is_empty() || values.len() > 2 {
        return Err(mlua::Error::RuntimeError(
            "SetMenuIsOpen expects (open: boolean, menuName: string?)".into(),
        ));
    }
    let Value::Boolean(open) = values[0] else {
        return Err(mlua::Error::RuntimeError(
            "SetMenuIsOpen expects a boolean".into(),
        ));
    };
    if let Some(menu_name) = values.get(1).filter(|v| !matches!(v, Value::Nil)) {
        let Value::String(raw) = menu_name else {
            return Err(mlua::Error::RuntimeError(
                "SetMenuIsOpen menuName must be a string".into(),
            ));
        };
        let bytes = raw.as_bytes();
        if bytes.len() > MAX_CORE_KEY_BYTES || bytes.contains(&0) {
            return Err(mlua::Error::RuntimeError(
                "SetMenuIsOpen menuName must be valid UTF-8 up to 256 bytes without NUL".into(),
            ));
        }
        let _ = raw.to_str()?;
    }
    let changed = with_gui_service_state(lua, ctx, |state| {
        let changed = state.menu_is_open != open;
        state.menu_is_open = open;
        changed
    });
    if changed && lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
        world::emit_property_changed_direct(lua, ctx, id, "MenuIsOpen")?;
        super::signals::fire(
            lua,
            ctx,
            id,
            if open { "MenuOpened" } else { "MenuClosed" },
            MultiValue::new(),
        )?;
    }
    Ok(MultiValue::new())
}

fn cas_is_live(ctx: &WorldRef, id: &str) -> bool {
    let world = ctx.borrow();
    world.nodes.class_name(id) == Some("ContextActionService") && world.nodes.is_live(id)
}

/// A ContextActionService string argument, cast as Roblox does (checked on a server):
/// a missing or nil one is "Argument N missing or nil", a number becomes its text and any
/// other value is coerced with the "argument #N expects a string" warning; arguments past
/// the declared ones are ignored.
fn cas_string_arg(lua: &Lua, values: &[Value], position: usize) -> mlua::Result<String> {
    match values.get(position - 1) {
        None | Some(Value::Nil) => Err(mlua::Error::RuntimeError(format!(
            "Argument {position} missing or nil"
        ))),
        Some(value) => reflected_string_arg(lua, value, position),
    }
}

/// Whether `name` is bound; if not, Roblox's SetTitle/SetDescription/SetImage/
/// SetPosition/GetButton warn (no stack) and do nothing.
fn cas_action_bound(lua: &Lua, ctx: &WorldRef, name: &str) -> mlua::Result<bool> {
    if with_context_action_state(lua, ctx, |state| state.actions.contains_key(name)) {
        return Ok(true);
    }
    super::source_helpers::engine_warning(
        lua,
        ctx,
        "ContextActionService could not find the function passed in, doing nothing.",
    )?;
    Ok(false)
}

/// Roblox (RobloxPlayer's ContextActionService bind, checked): each input is
/// an Enum.KeyCode, Enum.UserInputType or Enum.PlayerActions item, or a
/// string; anything else (nil, numbers, other enums) fails with this text,
/// which names BindAction for BindActionAtPriority too.
const CAS_INVALID_HOTKEY: &str = "ContextActionService:BindAction called with an invalid hotkey (should be either Enum.KeyCode, Enum.UserInputType or string)";

fn parse_context_input_item(lua: &Lua, value: &Value) -> mlua::Result<ContextInputItem> {
    ensure_enums(lua)?;
    match value {
        Value::String(text) => {
            return Ok(ContextInputItem {
                enum_type: "string",
                item_name: text.to_string_lossy().to_string(),
            })
        }
        Value::UserData(item) => {
            for enum_type in ["KeyCode", "UserInputType", "PlayerActions"] {
                if super::enums::enum_item_matches(item, enum_type)? {
                    return Ok(ContextInputItem {
                        enum_type,
                        item_name: super::enums::enum_item_name(item)?,
                    });
                }
            }
        }
        _ => {}
    }
    Err(mlua::Error::RuntimeError(CAS_INVALID_HOTKEY.into()))
}

/// BindAction's reflected arguments: Roblox's "Argument N missing or nil"
/// and "Unable to cast <value> to <type>" (checked on a server, where these
/// casts run before the local-script check).
fn cas_bind_name_arg(lua: &Lua, value: Option<&Value>) -> mlua::Result<String> {
    let text = match value {
        None | Some(Value::Nil) => return Err(mlua::Error::RuntimeError("Argument 1 missing or nil".into())),
        Some(Value::String(text)) => text.to_string_lossy().to_string(),
        Some(other) => {
            let tostring: mlua::Function = lua.globals().get("tostring")?;
            tostring.call::<mlua::LuaString>(other.clone())?.to_string_lossy().to_string()
        }
    };
    if text.is_empty() {
        return Err(mlua::Error::RuntimeError(
            "ContextActionService:BindAction called with an empty actionName".into(),
        ));
    }
    if text.len() > MAX_CONTEXT_ACTION_NAME_BYTES || text.contains('\0') {
        return Err(mlua::Error::RuntimeError(format!(
            "BindAction actionName must be 1..={MAX_CONTEXT_ACTION_NAME_BYTES} UTF-8 bytes without NUL"
        )));
    }
    Ok(text)
}

fn cas_bind_bool_arg(lua: &Lua, value: Option<&Value>, position: usize) -> mlua::Result<bool> {
    match value {
        None | Some(Value::Nil) => Err(mlua::Error::RuntimeError(format!("Argument {position} missing or nil"))),
        Some(Value::Boolean(flag)) => Ok(*flag),
        Some(Value::Integer(n)) => Ok(*n != 0),
        Some(Value::Number(n)) => Ok(*n != 0.0),
        Some(other) => Err(mlua::Error::RuntimeError(format!(
            "Unable to cast {} to bool",
            super::arg_cast::cast_source_name(lua, other)
        ))),
    }
}

fn cas_bind_int_arg(lua: &Lua, value: Option<&Value>, position: usize) -> mlua::Result<i32> {
    match value {
        None | Some(Value::Nil) => Err(mlua::Error::RuntimeError(format!("Argument {position} missing or nil"))),
        Some(Value::Boolean(flag)) => Ok(*flag as i32),
        Some(Value::Integer(n)) => Ok(super::arg_cast::int32_trunc(*n as f64)),
        Some(Value::Number(n)) => Ok(super::arg_cast::int32_trunc(*n)),
        Some(Value::String(text)) => super::arg_cast::strtod_prefix(&text.as_bytes())
            .map(super::arg_cast::int32_trunc)
            .ok_or_else(|| mlua::Error::RuntimeError("Unable to cast string to int".into())),
        Some(other) => Err(mlua::Error::RuntimeError(format!(
            "Unable to cast {} to int",
            super::arg_cast::cast_source_name(lua, other)
        ))),
    }
}

fn shrink_context_actions(actions: &mut HashMap<String, ContextActionEntry>) {
    if actions.is_empty() && actions.capacity() > 16 {
        actions.shrink_to(0);
    } else if actions.capacity() > 64 && actions.len() < actions.capacity() / 4 {
        actions.shrink_to(actions.len().max(16));
    }
}

fn disconnect_cas_input_listener(lua: &Lua, ctx: &WorldRef) {
    let old_uis = with_context_action_state(lua, ctx, |state| state.attached_uis_id.take());
    if let Some(uis_id) = old_uis {
        for sig in ["InputBegan", "InputChanged", "InputEnded"] {
            let _ = super::signals::disconnect_owned(lua, ctx, &uis_id, sig, CAS_INPUT_LISTENER_OWNER);
        }
    }
}

fn context_input_matches(item: &ContextInputItem, input_type: &str, key_code: &str) -> bool {
    match item.enum_type {
        "KeyCode" => input_type == "Keyboard" && item.item_name == key_code,
        "UserInputType" => item.item_name == input_type,
        "PlayerActions" => {
            input_type == "Keyboard"
                && match item.item_name.as_str() {
                    "CharacterForward" => matches!(key_code, "W" | "Up"),
                    "CharacterBackward" => matches!(key_code, "S" | "Down"),
                    "CharacterLeft" => matches!(key_code, "A" | "Left"),
                    "CharacterRight" => matches!(key_code, "D" | "Right"),
                    "CharacterJump" => key_code == "Space",
                    _ => false,
                }
        }
        _ => false,
    }
}

fn ensure_cas_input_listener(lua: &Lua, ctx: &WorldRef) -> mlua::Result<()> {
    if lua.app_data_ref::<super::signals::SignalHubRef>().is_none()
        || lua.app_data_ref::<super::scheduler::SchedulerRef>().is_none()
    {
        return Ok(());
    }
    let uis_id = {
        let world = ctx.borrow();
        world
            .services
            .get("UserInputService")
            .filter(|id| {
                world.nodes.class_name(id) == Some("UserInputService") && world.nodes.is_live(id)
            })
            .cloned()
            .or_else(|| world.nodes.first_live_id_of_class("UserInputService"))
    };
    let Some(uis_id) = uis_id else {
        return Ok(());
    };
    let previous = with_context_action_state(lua, ctx, |state| state.attached_uis_id.clone());
    if previous.as_deref() == Some(uis_id.as_str())
        && super::signals::owned_status(lua, ctx, &uis_id, "InputBegan", CAS_INPUT_LISTENER_OWNER)?
            .is_some_and(|(connected, _)| connected)
    {
        return Ok(());
    }
    if let Some(old_id) = previous {
        for sig in ["InputBegan", "InputChanged", "InputEnded"] {
            let _ = super::signals::disconnect_owned(lua, ctx, &old_id, sig, CAS_INPUT_LISTENER_OWNER);
        }
    }
    for (sig, forced_state) in [
        ("InputBegan", Some("Begin")),
        ("InputChanged", Some("Change")),
        ("InputEnded", None),
    ] {
        let weak = Rc::downgrade(ctx);
        let handler = lua.create_function(move |lua, (input_obj, processed): (Value, Value)| {
            let Some(ctx) = weak.upgrade() else {
                return Ok(());
            };
            let Value::UserData(ref input_ud) = input_obj else {
                return Ok(());
            };
            let (state_name, state_val) = if let Some(forced) = forced_state {
                ensure_enums(lua)?;
                (
                    forced.to_owned(),
                    Value::UserData(super::enums::enum_item(lua, "UserInputState", forced)?),
                )
            } else {
                let raw_name = input_ud
                    .get::<Value>("UserInputState")
                    .ok()
                    .and_then(|v| match v {
                        Value::UserData(ref ud) => super::enums::enum_item_name(ud).ok(),
                        _ => None,
                    })
                    .filter(|n| matches!(n.as_str(), "End" | "Cancel"))
                    .unwrap_or_else(|| "End".to_owned());
                ensure_enums(lua)?;
                let item = super::enums::enum_item(lua, "UserInputState", &raw_name)?;
                (raw_name, Value::UserData(item))
            };
            let Ok(type_val) = input_ud.get::<Value>("UserInputType") else {
                return Ok(());
            };
            let Ok(key_val) = input_ud.get::<Value>("KeyCode") else {
                return Ok(());
            };
            if matches!(processed, Value::Boolean(true))
                && !matches!(state_name.as_str(), "End" | "Cancel")
            {
                return Ok(());
            }
            let input_type = match &type_val {
                Value::UserData(ud) => super::enums::enum_item_name(ud).unwrap_or_default(),
                _ => return Ok(()),
            };
            let key_code = match &key_val {
                Value::UserData(ud) => super::enums::enum_item_name(ud).unwrap_or_default(),
                _ => String::new(),
            };
            let mut matched: Vec<(String, i32, u64, mlua::Function)> =
                with_context_action_state(lua, &ctx, |state| {
                    state
                        .actions
                        .iter()
                        .filter(|(_, entry)| {
                            entry
                                .input_types
                                .iter()
                                .any(|it| context_input_matches(it, &input_type, &key_code))
                        })
                        .map(|(name, entry)| {
                            (
                                name.clone(),
                                entry.priority_level,
                                entry.sequence,
                                entry.callback.clone(),
                            )
                        })
                        .collect()
                });
            if matched.is_empty() {
                return Ok(());
            }
            matched.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
            for (action_name, _, _, callback) in matched {
                let res: Value = callback.call((
                    action_name.as_str(),
                    state_val.clone(),
                    input_obj.clone(),
                ))?;
                if let Value::UserData(ref ud) = res {
                    if super::enums::enum_item_matches(ud, "ContextActionResult").unwrap_or(false)
                        && super::enums::enum_item_name(ud).ok().as_deref() == Some("Sink")
                    {
                        break;
                    }
                }
            }
            Ok(())
        })?;
        super::signals::connect_owned(
            lua,
            ctx,
            &uis_id,
            sig,
            handler,
            CAS_INPUT_LISTENER_OWNER,
            false,
        )?;
    }
    with_context_action_state(lua, ctx, |state| {
        state.attached_uis_id = Some(uis_id);
    });
    Ok(())
}

fn build_bound_action_info_table(
    lua: &Lua,
    entry: &ContextActionEntry,
) -> mlua::Result<mlua::Table> {
    ensure_enums(lua)?;
    let info = lua.create_table_with_capacity(0, 7)?;
    info.raw_set("createTouchButton", entry.create_touch_button)?;
    let inputs = lua.create_table_with_capacity(entry.input_types.len(), 0)?;
    for (idx, item) in entry.input_types.iter().enumerate() {
        if item.enum_type == "string" {
            inputs.raw_set(idx + 1, item.item_name.as_str())?;
            continue;
        }
        inputs.raw_set(
            idx + 1,
            super::enums::enum_item(lua, item.enum_type, &item.item_name)?,
        )?;
    }
    info.raw_set("inputTypes", inputs)?;
    info.raw_set("priorityLevel", entry.priority_level)?;
    if let Some(ref title) = entry.title {
        info.raw_set("title", title.as_str())?;
    }
    if let Some(ref description) = entry.description {
        info.raw_set("description", description.as_str())?;
    }
    if let Some(ref image) = entry.image {
        info.raw_set("image", image.as_str())?;
    }
    if let Some(ref pos) = entry.position {
        ensure_value_types(lua)?;
        info.raw_set("position", values::from_json(lua, pos)?)?;
    }
    Ok(info)
}

fn destroy_touch_button_if_live(lua: &Lua, ctx: &WorldRef, button_id: Option<String>) -> mlua::Result<()> {
    if let Some(btn_id) = button_id {
        if ctx.borrow().nodes.is_live(&btn_id) {
            world::destroy_instance(lua, ctx, &btn_id)?;
        }
    }
    Ok(())
}

fn context_action_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !cas_is_live(ctx, id) {
        return Err(expected("ContextActionService", method));
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "BindAction" | "BindActionAtPriority" | "BindActionToInputTypes" => {
            let with_priority = method == "BindActionAtPriority";
            // Roblox casts every argument first (in order), then checks the
            // name and the inputs.
            let callback = match values.get(1) {
                None | Some(Value::Nil) => {
                    return Err(mlua::Error::RuntimeError("Argument 2 missing or nil".into()))
                }
                Some(Value::Function(callback)) => callback.clone(),
                Some(other) => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "Unable to cast {} to Function",
                        super::arg_cast::cast_source_name(lua, other)
                    )))
                }
            };
            let create_touch_button = cas_bind_bool_arg(lua, values.get(2), 3)?;
            let (priority_level, first_input_idx) = if with_priority {
                (cas_bind_int_arg(lua, values.get(3), 4)?, 4)
            } else {
                (2000, 3)
            };
            let action_name = cas_bind_name_arg(lua, values.first())?;
            let callback = &callback;
            let raw_inputs = &values[first_input_idx..];
            if raw_inputs.len() > MAX_CONTEXT_INPUT_TYPES {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} accepts at most {MAX_CONTEXT_INPUT_TYPES} inputTypes"
                )));
            }
            let mut input_types = Vec::with_capacity(raw_inputs.len());
            for raw in raw_inputs {
                input_types.push(parse_context_input_item(lua, raw)?);
            }
            let callback_owned = callback.clone();
            let old_button = with_context_action_state(lua, ctx, |state| -> mlua::Result<Option<String>> {
                if !state.actions.contains_key(&action_name)
                    && state.actions.len() >= MAX_CONTEXT_ACTIONS
                {
                    return Err(mlua::Error::RuntimeError(format!(
                        "ContextActionService bound action limit ({MAX_CONTEXT_ACTIONS}) exceeded"
                    )));
                }
                let old_button = state
                    .actions
                    .remove(&action_name)
                    .and_then(|prev| prev.button_id);
                let seq = state.next_sequence;
                state.next_sequence = seq.wrapping_add(1);
                state.actions.insert(
                    action_name,
                    ContextActionEntry {
                        callback: callback_owned,
                        create_touch_button,
                        priority_level,
                        input_types,
                        title: None,
                        description: None,
                        image: None,
                        position: None,
                        button_id: None,
                        sequence: seq,
                    },
                );
                Ok(old_button)
            })?;
            destroy_touch_button_if_live(lua, ctx, old_button)?;
            ensure_cas_input_listener(lua, ctx)?;
        }
        "UnbindAction" => {
            let action_name = cas_string_arg(lua, &values, 1)?;
            let (old_button, now_empty) = with_context_action_state(lua, ctx, |state| {
                let old_btn = state
                    .actions
                    .remove(&action_name)
                    .and_then(|prev| prev.button_id);
                shrink_context_actions(&mut state.actions);
                (old_btn, state.actions.is_empty())
            });
            if now_empty {
                disconnect_cas_input_listener(lua, ctx);
            }
            destroy_touch_button_if_live(lua, ctx, old_button)?;
        }
        "UnbindAllActions" => {
            let old_buttons: Vec<String> = with_context_action_state(lua, ctx, |state| {
                let buttons = state
                    .actions
                    .drain()
                    .filter_map(|(_, entry)| entry.button_id)
                    .collect();
                shrink_context_actions(&mut state.actions);
                buttons
            });
            disconnect_cas_input_listener(lua, ctx);
            for btn_id in old_buttons {
                destroy_touch_button_if_live(lua, ctx, Some(btn_id))?;
            }
        }
        "GetBoundActionInfo" => {
            let action_name = cas_string_arg(lua, &values, 1)?;
            let table = with_context_action_state(lua, ctx, |state| match state.actions.get(&action_name) {
                Some(entry) => build_bound_action_info_table(lua, entry),
                None => lua.create_table(),
            })?;
            out.push_back(Value::Table(table));
        }
        "GetAllBoundActionInfo" => {
            let table = with_context_action_state(lua, ctx, |state| -> mlua::Result<mlua::Table> {
                let all = lua.create_table_with_capacity(0, state.actions.len())?;
                for (name, entry) in &state.actions {
                    all.raw_set(name.as_str(), build_bound_action_info_table(lua, entry)?)?;
                }
                Ok(all)
            })?;
            out.push_back(Value::Table(table));
        }
        "SetTitle" | "SetDescription" | "SetImage" => {
            let action_name = cas_string_arg(lua, &values, 1)?;
            let text = cas_string_arg(lua, &values, 2)?;
            if !cas_action_bound(lua, ctx, &action_name)? {
                return Ok(out);
            }
            let sync_image_btn = with_context_action_state(lua, ctx, |state| {
                let Some(entry) = state.actions.get_mut(&action_name) else {
                    return None;
                };
                match method {
                    "SetTitle" => {
                        entry.title = Some(text);
                        None
                    }
                    "SetDescription" => {
                        entry.description = Some(text);
                        None
                    }
                    "SetImage" => {
                        entry.image = Some(text.clone());
                        entry.button_id.clone().map(|btn_id| (btn_id, text))
                    }
                    _ => unreachable!(),
                }
            });
            if let Some((btn_id, image_str)) = sync_image_btn {
                if ctx.borrow().nodes.is_live(&btn_id) {
                    world::set_property(lua, ctx, &btn_id, "Image", json!(image_str))?;
                }
            }
        }
        "SetPosition" => {
            let action_name = cas_string_arg(lua, &values, 1)?;
            ensure_value_types(lua)?;
            let encoded = match values.get(1) {
                None | Some(Value::Nil) => {
                    return Err(mlua::Error::RuntimeError("Argument 2 missing or nil".into()))
                }
                Some(value) => values::to_json(lua, value)?,
            };
            if encoded.get("$udim2").is_none() {
                return Err(mlua::Error::RuntimeError(format!(
                    "Unable to cast {} to UDim2",
                    super::arg_cast::cast_source_name(lua, &values[1])
                )));
            }
            if !cas_action_bound(lua, ctx, &action_name)? {
                return Ok(out);
            }
            let sync_pos_btn = with_context_action_state(lua, ctx, |state| {
                let Some(entry) = state.actions.get_mut(&action_name) else {
                    return None;
                };
                entry.position = Some(encoded.clone());
                entry.button_id.clone().map(|btn_id| (btn_id, encoded))
            });
            if let Some((btn_id, pos_json)) = sync_pos_btn {
                if ctx.borrow().nodes.is_live(&btn_id) {
                    world::set_property(lua, ctx, &btn_id, "Position", pos_json)?;
                }
            }
        }
        "GetButton" => {
            // Roblox casts this name without the "expects a string" warning
            // (checked on a server): a name that is no string or number finds nothing.
            let action_name = match values.first() {
                None | Some(Value::Nil) => {
                    return Err(mlua::Error::RuntimeError("Argument 1 missing or nil".into()))
                }
                Some(value @ (Value::String(_) | Value::Integer(_) | Value::Number(_))) => {
                    Some(reflected_string_arg(lua, value, 1)?)
                }
                Some(_) => None,
            };
            let action_name = match action_name {
                Some(name) if cas_action_bound(lua, ctx, &name)? => name,
                _ => {
                    out.push_back(Value::Nil);
                    return Ok(out);
                }
            };
            enum ButtonState {
                None,
                Existing(String),
                NeedsCreate {
                    image: Option<String>,
                    position: Option<Json>,
                },
            }
            let status = with_context_action_state(lua, ctx, |state| {
                let Some(entry) = state.actions.get(&action_name) else {
                    return ButtonState::None;
                };
                if !entry.create_touch_button {
                    return ButtonState::None;
                }
                if let Some(ref btn_id) = entry.button_id {
                    if ctx.borrow().nodes.is_live(btn_id) {
                        return ButtonState::Existing(btn_id.clone());
                    }
                }
                ButtonState::NeedsCreate {
                    image: entry.image.clone(),
                    position: entry.position.clone(),
                }
            });
            match status {
                ButtonState::None => out.push_back(Value::Nil),
                ButtonState::Existing(btn_id) => {
                    out.push_back(world::instance(lua, ctx, &btn_id)?);
                }
                ButtonState::NeedsCreate { image, position } => {
                    let btn_val = world::create_instance(lua, ctx, "ImageButton", None)?;
                    let btn_id = world::instance_id(&btn_val).ok_or_else(|| {
                        mlua::Error::RuntimeError("could not create ContextActionButton".into())
                    })?;
                    world::set_property(lua, ctx, &btn_id, "Name", json!("ContextActionButton"))?;
                    if let Some(img) = image {
                        world::set_property(lua, ctx, &btn_id, "Image", json!(img))?;
                    }
                    if let Some(pos) = position {
                        world::set_property(lua, ctx, &btn_id, "Position", pos)?;
                    }
                    with_context_action_state(lua, ctx, |state| {
                        if let Some(entry) = state.actions.get_mut(&action_name) {
                            if entry.create_touch_button {
                                entry.button_id = Some(btn_id);
                            }
                        }
                    });
                    out.push_back(btn_val);
                }
            }
        }
        _ => return Err(expected("ContextActionService", method)),
    }
    Ok(out)
}

fn cas_signal_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    if !cas_is_live(ctx, id) {
        return Ok(None);
    }
    match key {
        "LocalToolEquipped" | "LocalToolUnequipped" => {
            super::signals::signal(lua, ctx, id, key).map(Some)
        }
        _ => Ok(None),
    }
}

fn cas_readonly_setter(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    _value: Value,
) -> mlua::Result<bool> {
    if ctx.borrow().nodes.class_name(id) == Some("ContextActionService") {
        return Err(mlua::Error::RuntimeError(format!(
            "property '{key}' is read-only"
        )));
    }
    Ok(false)
}

fn selection_is_live(ctx: &WorldRef, id: &str) -> bool {
    let world = ctx.borrow();
    world.nodes.class_name(id) == Some("Selection") && world.nodes.is_live(id)
}

fn prune_selection_list(ctx: &WorldRef, selected: &mut Vec<String>) {
    {
        let world = ctx.borrow();
        selected.retain(|inst_id| world.nodes.is_live(inst_id));
    }
    if selected.is_empty() && selected.capacity() > 16 {
        selected.shrink_to(0);
    } else if selected.capacity() > 64 && selected.len() < selected.capacity() / 4 {
        selected.shrink_to(selected.len().max(16));
    }
}

fn parse_selection_table(
    ctx: &WorldRef,
    value: &Value,
    method: &str,
) -> mlua::Result<Vec<String>> {
    let Value::Table(table) = value else {
        return Err(mlua::Error::RuntimeError(format!(
            "Selection:{method} expects an array table of Instances"
        )));
    };
    let mut pair_count = 0usize;
    for pair in table.pairs::<Value, Value>() {
        let (k, _) = pair?;
        pair_count += 1;
        if pair_count > MAX_SELECTION_ITEMS {
            return Err(mlua::Error::RuntimeError(format!(
                "Selection:{method} accepts at most {MAX_SELECTION_ITEMS} Instances"
            )));
        }
        let valid_index = match k {
            Value::Integer(idx) => idx >= 1,
            Value::Number(idx) => idx.is_finite() && idx >= 1.0 && idx.fract() == 0.0,
            _ => false,
        };
        if !valid_index {
            return Err(mlua::Error::RuntimeError(format!(
                "Selection:{method} expects a 1-indexed array table of Instances"
            )));
        }
    }
    let mut ids = Vec::with_capacity(pair_count);
    for idx in 1..=pair_count {
        let item: Value = table.raw_get(idx)?;
        let Some(inst_id) = world::instance_id(&item) else {
            return Err(mlua::Error::RuntimeError(format!(
                "Selection:{method} expects a contiguous 1-indexed array table of Instances"
            )));
        };
        if !world::instance_belongs_to(&item, ctx) || !ctx.borrow().nodes.contains_key(&inst_id) {
            return Err(mlua::Error::RuntimeError(
                "selected Instance belongs to a different world".into(),
            ));
        }
        ids.push(inst_id);
    }
    Ok(ids)
}

fn selection_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !selection_is_live(ctx, id) {
        return Err(expected("Selection", method));
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "Get" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "Selection:Get takes no arguments".into(),
                ));
            }
            let live_ids = with_selection_state(lua, ctx, |state| {
                prune_selection_list(ctx, &mut state.selected);
                state.selected.clone()
            });
            let table = lua.create_table_with_capacity(live_ids.len(), 0)?;
            for (idx, inst_id) in live_ids.iter().enumerate() {
                table.raw_set(idx + 1, world::instance(lua, ctx, inst_id)?)?;
            }
            out.push_back(Value::Table(table));
        }
        "Set" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "Selection:Set expects one table argument".into(),
                ));
            }
            let raw_ids = parse_selection_table(ctx, &values[0], "Set")?;
            let mut seen = HashSet::with_capacity(raw_ids.len());
            let mut next = Vec::with_capacity(raw_ids.len());
            {
                let world = ctx.borrow();
                for inst_id in raw_ids {
                    if world.nodes.is_live(&inst_id) && seen.insert(inst_id.clone()) {
                        next.push(inst_id);
                    }
                }
            }
            let changed = with_selection_state(lua, ctx, |state| {
                prune_selection_list(ctx, &mut state.selected);
                let changed = state.selected != next;
                state.selected = next;
                prune_selection_list(ctx, &mut state.selected);
                changed
            });
            if changed && lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
                super::signals::fire(lua, ctx, id, "SelectionChanged", MultiValue::new())?;
            }
        }
        "Add" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "Selection:Add expects one table argument".into(),
                ));
            }
            let raw_ids = parse_selection_table(ctx, &values[0], "Add")?;
            let changed = with_selection_state(lua, ctx, |state| -> mlua::Result<bool> {
                prune_selection_list(ctx, &mut state.selected);
                let mut seen: HashSet<String> = state.selected.iter().cloned().collect();
                let mut to_append = Vec::new();
                {
                    let world = ctx.borrow();
                    for inst_id in raw_ids {
                        if world.nodes.is_live(&inst_id) && seen.insert(inst_id.clone()) {
                            to_append.push(inst_id);
                        }
                    }
                }
                if state.selected.len().saturating_add(to_append.len()) > MAX_SELECTION_ITEMS {
                    return Err(mlua::Error::RuntimeError(format!(
                        "Selection limit ({MAX_SELECTION_ITEMS}) exceeded"
                    )));
                }
                let changed = !to_append.is_empty();
                state.selected.extend(to_append);
                Ok(changed)
            })?;
            if changed && lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
                super::signals::fire(lua, ctx, id, "SelectionChanged", MultiValue::new())?;
            }
        }
        "Remove" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "Selection:Remove expects one table argument".into(),
                ));
            }
            let raw_ids = parse_selection_table(ctx, &values[0], "Remove")?;
            let remove_set: HashSet<String> = raw_ids.into_iter().collect();
            let changed = with_selection_state(lua, ctx, |state| {
                prune_selection_list(ctx, &mut state.selected);
                let before_len = state.selected.len();
                state.selected.retain(|existing| !remove_set.contains(existing));
                prune_selection_list(ctx, &mut state.selected);
                state.selected.len() != before_len
            });
            if changed && lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
                super::signals::fire(lua, ctx, id, "SelectionChanged", MultiValue::new())?;
            }
        }
        _ => return Err(expected("Selection", method)),
    }
    Ok(out)
}

fn selection_signal_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    _key: &str,
) -> mlua::Result<Option<Value>> {
    if !selection_is_live(ctx, id) {
        return Ok(None);
    }
    super::signals::signal(lua, ctx, id, "SelectionChanged").map(Some)
}

fn selection_readonly_setter(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    _value: Value,
) -> mlua::Result<bool> {
    if ctx.borrow().nodes.class_name(id) == Some("Selection") {
        return Err(mlua::Error::RuntimeError(format!(
            "property '{key}' is read-only"
        )));
    }
    Ok(false)
}

/// `InstanceHandle` registers a built-in userdata method `Remove` (`Parent = nil`)
/// which shadows `World::methods` lookups for `"Remove"`. Wrap that entry in
/// the userdata method table so `Selection:Remove(instances)` dispatches to
/// `selection_method` while all other `Instance:Remove()` calls run unchanged.
fn install_selection_remove_dispatch(lua: &Lua, ctx: &WorldRef) -> mlua::Result<()> {
    if lua.app_data_ref::<SelectionWorldRegistry>().is_none() {
        lua.set_app_data(SelectionWorldRegistry::default());
    }
    {
        let reg = lua
            .app_data_ref::<SelectionWorldRegistry>()
            .expect("SelectionWorldRegistry installed")
            .clone();
        let mut reg = reg.borrow_mut();
        reg.retain(|w| w.strong_count() > 0);
        let weak = Rc::downgrade(ctx);
        if !reg.iter().any(|existing| Weak::ptr_eq(existing, &weak)) {
            reg.push(weak);
        }
    }
    if lua.app_data_ref::<SelectionRemoveHookInstalled>().is_some() {
        return Ok(());
    }
    let sample = match lua.globals().get::<Value>("game")? {
        Value::UserData(ud) => Some(ud),
        _ => ctx
            .borrow()
            .services
            .get("Selection")
            .cloned()
            .and_then(|id| world::instance(lua, ctx, &id).ok())
            .and_then(|v| match v {
                Value::UserData(ud) => Some(ud),
                _ => None,
            }),
    };
    let Some(sample_ud) = sample else {
        return Ok(());
    };
    let methods_table: Option<mlua::Table> = unsafe {
        lua.exec_raw((sample_ud,), |state| {
            let ud_slot = mlua::ffi::lua_gettop(state);
            if mlua::ffi::lua_getmetatable(state, ud_slot) == 0 {
                mlua::ffi::lua_remove(state, ud_slot);
                mlua::ffi::lua_pushnil(state);
                return;
            }
            let mt_slot = mlua::ffi::lua_gettop(state);
            mlua::ffi::lua_pushlstring(state, b"__index".as_ptr().cast(), 7);
            mlua::ffi::lua_rawget(state, mt_slot);
            let idx_slot = mlua::ffi::lua_gettop(state);
            let mut found = false;
            if mlua::ffi::lua_isfunction(state, idx_slot) != 0 {
                for up_idx in 1..=6 {
                    if mlua::ffi::lua_getupvalue(state, idx_slot, up_idx).is_null() {
                        break;
                    }
                    let up_slot = mlua::ffi::lua_gettop(state);
                    let is_methods = if mlua::ffi::lua_istable(state, up_slot) != 0 {
                        mlua::ffi::lua_pushlstring(state, b"Remove".as_ptr().cast(), 6);
                        mlua::ffi::lua_rawget(state, up_slot);
                        let has_remove = mlua::ffi::lua_isfunction(state, -1) != 0;
                        mlua::ffi::lua_pop(state, 1);
                        mlua::ffi::lua_pushlstring(state, b"Destroy".as_ptr().cast(), 7);
                        mlua::ffi::lua_rawget(state, up_slot);
                        let has_destroy = mlua::ffi::lua_isfunction(state, -1) != 0;
                        mlua::ffi::lua_pop(state, 1);
                        has_remove && has_destroy
                    } else {
                        false
                    };
                    if is_methods {
                        found = true;
                        break;
                    }
                    mlua::ffi::lua_pop(state, 1);
                }
            }
            if !found {
                mlua::ffi::lua_pushnil(state);
            }
            // Stack has: ud_slot, mt_slot, idx_slot, result_slot
            mlua::ffi::lua_remove(state, idx_slot);
            mlua::ffi::lua_remove(state, mt_slot);
            mlua::ffi::lua_remove(state, ud_slot);
        })
    }?;
    let Some(methods_table) = methods_table else {
        return Ok(());
    };
    let old_remove: mlua::Function = methods_table.raw_get("Remove")?;
    let wrapped = lua.create_function(move |lua, mut all_args: MultiValue| {
        if let Some(receiver) = all_args.front() {
            if let Some(inst_id) = world::instance_id(receiver) {
                let matched_ctx = lua
                    .app_data_ref::<SelectionWorldRegistry>()
                    .and_then(|reg| {
                        reg.borrow().iter().find_map(|weak| {
                            let ctx = weak.upgrade()?;
                            (world::instance_belongs_to(receiver, &ctx)
                                && ctx.borrow().nodes.class_name(&inst_id) == Some("Selection"))
                            .then_some(ctx)
                        })
                    });
                if let Some(ctx) = matched_ctx {
                    let _ = all_args.pop_front();
                    return selection_method(lua, &ctx, &inst_id, "Remove", all_args);
                }
            }
        }
        old_remove.call::<MultiValue>(all_args)
    })?;
    unsafe {
        lua.exec_raw::<()>((methods_table, wrapped), |state| {
            let fn_slot = mlua::ffi::lua_gettop(state);
            let tbl_slot = fn_slot - 1;
            let was_readonly = mlua::ffi::lua_getreadonly(state, tbl_slot);
            if was_readonly != 0 {
                mlua::ffi::lua_setreadonly(state, tbl_slot, 0);
            }
            mlua::ffi::lua_pushlstring(state, b"Remove".as_ptr().cast(), 6);
            mlua::ffi::lua_pushvalue(state, fn_slot);
            mlua::ffi::lua_rawset(state, tbl_slot);
            if was_readonly != 0 {
                mlua::ffi::lua_setreadonly(state, tbl_slot, 1);
            }
            mlua::ffi::lua_pop(state, 2);
        })?;
    }
    lua.set_app_data(SelectionRemoveHookInstalled);
    Ok(())
}

fn sound_service_is_live(ctx: &WorldRef, id: &str) -> bool {
    let world = ctx.borrow();
    world.nodes.class_name(id) == Some("SoundService") && world.nodes.is_live(id)
}

fn sound_service_effective_reverb(lua: &Lua, ctx: &WorldRef, id: &str) -> String {
    if let Some(override_name) =
        with_sound_service_state(lua, ctx, |state| state.ambient_reverb.clone())
    {
        return override_name;
    }
    if let Ok(val) = world::get_property(ctx, id, "AmbientReverb") {
        if let Some(name) = val
            .get("$enum")
            .filter(|e| e.get("type").and_then(Json::as_str) == Some("ReverbType"))
            .and_then(|e| e.get("name"))
            .and_then(Json::as_str)
        {
            return name.to_owned();
        }
    }
    let _ = lua;
    "NoReverb".to_owned()
}

fn sound_service_effective_f64(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    default: f64,
    allow_zero: bool,
) -> f64 {
    let local = with_sound_service_state(lua, ctx, |state| match key {
        "DistanceFactor" => state.distance_factor,
        "DopplerScale" => state.doppler_scale,
        "RolloffScale" => state.rolloff_scale,
        _ => None,
    });
    if let Some(num) = local {
        return num;
    }
    if let Ok(val) = world::get_property(ctx, id, key) {
        if let Some(num) = val
            .as_f64()
            .filter(|n| n.is_finite() && if allow_zero { *n >= 0.0 } else { *n > 0.0 })
        {
            return num;
        }
    }
    let _ = lua;
    default
}

fn sound_service_effective_respect_fe(lua: &Lua, ctx: &WorldRef, id: &str) -> bool {
    if let Some(flag) =
        with_sound_service_state(lua, ctx, |state| state.respect_filtering_enabled)
    {
        return flag;
    }
    if let Ok(val) = world::get_property(ctx, id, "RespectFilteringEnabled") {
        if let Some(flag) = val.as_bool() {
            return flag;
        }
    }
    let _ = lua;
    true
}

fn sound_service_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    if !sound_service_is_live(ctx, id) {
        return Ok(None);
    }
    match key {
        "AmbientReverb" => {
            ensure_enums(lua)?;
            let reverb = sound_service_effective_reverb(lua, ctx, id);
            Ok(Some(Value::UserData(super::enums::enum_item(
                lua,
                "ReverbType",
                &reverb,
            )?)))
        }
        "DistanceFactor" => Ok(Some(Value::Number(sound_service_effective_f64(
            lua,
            ctx,
            id,
            "DistanceFactor",
            3.33,
            false,
        )))),
        "DopplerScale" => Ok(Some(Value::Number(sound_service_effective_f64(
            lua,
            ctx,
            id,
            "DopplerScale",
            1.0,
            true,
        )))),
        "RolloffScale" => Ok(Some(Value::Number(sound_service_effective_f64(
            lua,
            ctx,
            id,
            "RolloffScale",
            1.0,
            true,
        )))),
        "RespectFilteringEnabled" => Ok(Some(Value::Boolean(
            sound_service_effective_respect_fe(lua, ctx, id),
        ))),
        _ => Ok(None),
    }
}

fn sound_service_setter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    value: Value,
) -> mlua::Result<bool> {
    if !sound_service_is_live(ctx, id) {
        return Ok(false);
    }
    let changed = match key {
        "AmbientReverb" => {
            ensure_enums(lua)?;
            let Value::UserData(ref item) = value else {
                return Err(mlua::Error::RuntimeError(
                    "SoundService.AmbientReverb must be an Enum.ReverbType item".into(),
                ));
            };
            if !super::enums::enum_item_matches(item, "ReverbType")? {
                return Err(mlua::Error::RuntimeError(
                    "SoundService.AmbientReverb must be an Enum.ReverbType item".into(),
                ));
            }
            let next = super::enums::enum_item_name(item)?;
            let prev = sound_service_effective_reverb(lua, ctx, id);
            with_sound_service_state(lua, ctx, |state| {
                state.ambient_reverb = Some(next.clone());
            });
            prev != next
        }
        "DistanceFactor" => {
            let num = match value {
                Value::Integer(n) => n as f64,
                Value::Number(n) => n,
                _ => {
                    return Err(mlua::Error::RuntimeError(
                        "SoundService.DistanceFactor must be a positive finite number".into(),
                    ))
                }
            };
            if !num.is_finite() || num <= 0.0 {
                return Err(mlua::Error::RuntimeError(
                    "SoundService.DistanceFactor must be greater than 0".into(),
                ));
            }
            let prev =
                sound_service_effective_f64(lua, ctx, id, "DistanceFactor", 3.33, false);
            with_sound_service_state(lua, ctx, |state| {
                state.distance_factor = Some(num);
            });
            (prev - num).abs() > f64::EPSILON
        }
        "DopplerScale" | "RolloffScale" => {
            let num = match value {
                Value::Integer(n) => n as f64,
                Value::Number(n) => n,
                _ => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "SoundService.{key} must be a non-negative finite number"
                    )))
                }
            };
            if !num.is_finite() || num < 0.0 {
                return Err(mlua::Error::RuntimeError(format!(
                    "SoundService.{key} must be greater than or equal to 0"
                )));
            }
            let prev = sound_service_effective_f64(lua, ctx, id, key, 1.0, true);
            with_sound_service_state(lua, ctx, |state| {
                if key == "DopplerScale" {
                    state.doppler_scale = Some(num);
                } else {
                    state.rolloff_scale = Some(num);
                }
            });
            (prev - num).abs() > f64::EPSILON
        }
        "RespectFilteringEnabled" => {
            let Value::Boolean(flag) = value else {
                return Err(mlua::Error::RuntimeError(
                    "SoundService.RespectFilteringEnabled must be a boolean".into(),
                ));
            };
            let prev = sound_service_effective_respect_fe(lua, ctx, id);
            with_sound_service_state(lua, ctx, |state| {
                state.respect_filtering_enabled = Some(flag);
            });
            prev != flag
        }
        _ => return Ok(false),
    };
    if changed && lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
        world::emit_property_changed_direct(lua, ctx, id, key)?;
    }
    Ok(true)
}

fn sound_service_play_local_sound(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !sound_service_is_live(ctx, id) {
        return Err(expected("SoundService", "PlayLocalSound"));
    }
    let values = collect_args(args);
    if values.len() != 1 {
        return Err(mlua::Error::RuntimeError(
            "PlayLocalSound expects one Sound Instance".into(),
        ));
    }
    let target = &values[0];
    let Some(sound_id) = world::instance_id(target) else {
        return Err(mlua::Error::RuntimeError(
            "PlayLocalSound expects a Sound Instance".into(),
        ));
    };
    if !world::instance_belongs_to(target, ctx) || !ctx.borrow().nodes.contains_key(&sound_id) {
        return Err(mlua::Error::RuntimeError(
            "Sound belongs to a different world".into(),
        ));
    }
    if !world::is_a(ctx, &sound_id, "Sound") {
        return Err(mlua::Error::RuntimeError(
            "PlayLocalSound expects a Sound Instance".into(),
        ));
    }
    if !ctx.borrow().nodes.is_live(&sound_id) {
        return Err(mlua::Error::RuntimeError(
            "PlayLocalSound requires a live Sound".into(),
        ));
    }
    // Delegate to `Sound:Play` when `playback::install` is active so local
    // `PlaybackStore` state and `Played` stay 100% unified; otherwise update
    // engine-local play state directly without fabricating network effects.
    if let Value::UserData(ref ud) = target {
        if let Ok(Value::Function(play_fn)) = ud.get::<Value>("Play") {
            if !super::reflection::is_stand_in(lua, &play_fn) {
                play_fn.call::<()>(Value::UserData(ud.clone()))?;
                return Ok(MultiValue::new());
            }
        }
    }
    let sound_uri = world::get_property(ctx, &sound_id, "SoundId")
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let was_playing = world::get_property(ctx, &sound_id, "Playing")
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let _ = world::set_engine_property(ctx, &sound_id, "Playing", json!(true), None);
    let _ = world::set_engine_property(ctx, &sound_id, "IsPlaying", json!(true), None);
    let _ = world::set_engine_property(ctx, &sound_id, "IsPaused", json!(false), None);
    if lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
        if !was_playing {
            for prop in ["Playing", "IsPlaying", "IsPaused"] {
                world::emit_property_changed_direct(lua, ctx, &sound_id, prop)?;
            }
        }
        super::signals::fire(
            lua,
            ctx,
            &sound_id,
            "Played",
            MultiValue::from_vec(vec![Value::String(lua.create_string(&sound_uri)?)]),
        )?;
    }
    Ok(MultiValue::new())
}

fn sound_fallback_played_getter(lua: &Lua, ctx: &WorldRef, id: &str) -> mlua::Result<Option<Value>> {
    if !world::is_a(ctx, id, "Sound") {
        return Ok(None);
    }
    super::signals::signal(lua, ctx, id, "Played").map(Some)
}

fn sound_fallback_is_playing_getter(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
) -> mlua::Result<Option<Value>> {
    if !world::is_a(ctx, id, "Sound") {
        return Ok(None);
    }
    let playing = world::get_property(ctx, id, "IsPlaying")
        .or_else(|_| world::get_property(ctx, id, "Playing"))
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Ok(Some(Value::Boolean(playing)))
}

fn sound_fallback_is_paused_getter(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
) -> mlua::Result<Option<Value>> {
    if !world::is_a(ctx, id, "Sound") {
        return Ok(None);
    }
    let paused = world::get_property(ctx, id, "IsPaused")
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or_else(|| {
            !world::get_property(ctx, id, "Playing")
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        });
    Ok(Some(Value::Boolean(paused)))
}

/// Local service surface for the remaining startup services. They report the
/// already-known local session facts without making network requests.
fn misc_service(lua: &Lua, ctx: &WorldRef, id: &str, method: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    let values: Vec<Value> = args.into_iter().collect();
    let class = ctx
        .borrow()
        .nodes
        .class_name(id)
        .map(str::to_owned)
        .unwrap_or_default();
    let mut out = MultiValue::new();
    match (class.as_str(), method) {
        ("Teams", "GetTeams" | "getTeams") => {
            // Single array return, like the engine.
            let table = lua.create_table()?;
            let mut index = 0;
            for child in world::children(ctx, id) {
                if world::is_a(ctx, &child, "Team") {
                    index += 1;
                    table.set(index, world::instance(lua, ctx, &child)?)?;
                }
            }
            out.push_back(Value::Table(table));
        }
        ("Teams", "RebalanceTeams") => {}
        ("ReplicatedFirst", "IsDefaultLoadingGuiRemoved") => out.push_back(Value::Boolean(false)),
        ("ReplicatedFirst", "IsFinishedReplicating") => {
            // Replication tag 12 (or the whole initial world, which follows it).
            let world = ctx.borrow();
            let finished = ["replicated_first_complete", "initial_replication_complete"]
                .iter()
                .any(|key| world.snapshot.get(*key).and_then(Json::as_bool) == Some(true));
            out.push_back(Value::Boolean(finished))
        }
        ("ReplicatedFirst", "RemoveDefaultLoadingScreen" | "SetDefaultLoadingGuiRemoved") => {}
        ("ContentProvider", "Preload" | "PreloadAsync") => {}
        ("ContentProvider", "ListEncryptedAssets") => {
            let table = lua.create_table()?;
            for (index, id) in crate::asset_crypto::encrypted_assets().into_iter().enumerate() {
                table.set(index + 1, lua.create_string(format!("rbxassetid://{id}"))?)?;
            }
            out.push_back(Value::Table(table));
        }
        ("ContentProvider", "GetFailedRequests") => {
            // Only decryption failures are tracked locally; the engine reports
            // these as asset ids so a retry loop can act on them.
            let table = lua.create_table()?;
            for (index, (id, _why)) in crate::asset_crypto::failures().into_iter().enumerate() {
                table.set(index + 1, lua.create_string(format!("rbxassetid://{id}"))?)?;
            }
            out.push_back(Value::Table(table));
        }
        ("ContentProvider", "GetDetailedFailedRequests") => {
            let table = lua.create_table()?;
            for (index, (id, why)) in crate::asset_crypto::failures().into_iter().enumerate() {
                let row = lua.create_table()?;
                row.set("requestId", format!("rbxassetid://{id}"))?;
                row.set("statusCode", 0)?;
                row.set("message", why)?;
                table.set(index + 1, row)?;
            }
            out.push_back(Value::Table(table));
        }
        ("ContentProvider", "GetDependencyContentIds") => {
            out.push_back(Value::Table(lua.create_table()?))
        }
        ("ContentProvider", "RegisterDefaultEncryptionKey") => {
            // Same spelling as RegisterEncryptedAsset but session-wide.
            let text = text_arg(&values, 0, "encryption key")?;
            crate::asset_crypto::register_default(&text)
                .map_err(|e| mlua::Error::RuntimeError(e.code().into()))?;
        }
        ("ContentProvider", "RegisterSessionEncryptedAsset") => {
            let id = asset_id_arg(&values, 0)?;
            let text = text_arg(&values, 1, "session key")?;
            crate::asset_crypto::register_asset(id, &text)
                .map_err(|e| mlua::Error::RuntimeError(e.code().into()))?;
        }
        ("ContentProvider", "RegisterEncryptedAsset") => {
            let id = asset_id_arg(&values, 0)?;
            let text = text_arg(&values, 1, "encryption key")?;
            crate::asset_crypto::register_asset(id, &text)
                .map_err(|e| mlua::Error::RuntimeError(e.code().into()))?;
        }
        ("ContentProvider", "UnregisterDefaultEncryptionKey") => {
            crate::asset_crypto::clear_default()
        }
        ("ContentProvider", "UnregisterEncryptedAsset") => {
            crate::asset_crypto::unregister_asset(asset_id_arg(&values, 0)?)
        }
        ("ContentProvider", "SetBaseUrl") => {}
        ("ContentProvider", "GetAssetFetchStatus") => {
            // 0 = not fetched, 1 = decrypted successfully, 2 = failed.
            let status = match asset_id_arg(&values, 0) {
                Ok(id) if crate::asset_crypto::failures().iter().any(|(f, _)| *f == id) => 2,
                Ok(_) => 1,
                Err(_) => 0,
            };
            out.push_back(Value::Integer(status));
        }
        _ => return Err(expected(&class, method)),
    }
    Ok(out)
}

/// Text argument at `index`, trimmed and bounded.
fn text_arg(values: &[Value], index: usize, what: &str) -> mlua::Result<String> {
    let Some(Value::String(text)) = values.get(index) else {
        return Err(mlua::Error::RuntimeError(format!(
            "{what} must be a string"
        )));
    };
    Ok(text.to_str()?.to_string())
}

/// Asset id from either `rbxassetid://N`, a URL, or a bare number/string.
fn asset_id_arg(values: &[Value], index: usize) -> mlua::Result<u64> {
    let id = match values.get(index) {
        Some(Value::Integer(v)) if *v > 0 => *v as u64,
        Some(Value::Number(v)) if *v > 0.0 && v.fract() == 0.0 => *v as u64,
        Some(Value::String(text)) => {
            let text = text.to_str()?;
            let digits = text
                .trim()
                .trim_start_matches("rbxassetid://")
                .rsplit(['/', '='])
                .next()
                .unwrap_or("");
            digits
                .parse::<u64>()
                .map_err(|_| mlua::Error::RuntimeError("invalid asset id".into()))?
        }
        _ => return Err(mlua::Error::RuntimeError("asset id required".into())),
    };
    if id == 0 {
        return Err(mlua::Error::RuntimeError("asset id required".into()));
    }
    Ok(id)
}

macro_rules! misc_wrapper {
    ($name:ident, $method:literal) => {
        fn $name(lua: &Lua, ctx: &WorldRef, id: &str, args: MultiValue) -> mlua::Result<MultiValue> {
            misc_service(lua, ctx, id, $method, args)
        }
    };
}
misc_wrapper!(teams_get, "GetTeams");
misc_wrapper!(teams_rebalance, "RebalanceTeams");
misc_wrapper!(replicated_first_removed, "IsDefaultLoadingGuiRemoved");
misc_wrapper!(replicated_first_finished, "IsFinishedReplicating");
misc_wrapper!(replicated_first_remove_loading, "RemoveDefaultLoadingScreen");
misc_wrapper!(replicated_first_set_removed, "SetDefaultLoadingGuiRemoved");
misc_wrapper!(content_preload, "Preload");
misc_wrapper!(content_preload_async, "PreloadAsync");
misc_wrapper!(content_failed, "GetFailedRequests");
misc_wrapper!(content_failed_detailed, "GetDetailedFailedRequests");
misc_wrapper!(content_status, "GetAssetFetchStatus");
misc_wrapper!(content_register_default, "RegisterDefaultEncryptionKey");
misc_wrapper!(content_register_session_asset, "RegisterSessionEncryptedAsset");
misc_wrapper!(content_register_asset, "RegisterEncryptedAsset");
misc_wrapper!(content_unregister_default, "UnregisterDefaultEncryptionKey");
misc_wrapper!(content_unregister_asset, "UnregisterEncryptedAsset");
misc_wrapper!(content_list_encrypted, "ListEncryptedAssets");
misc_wrapper!(content_set_base_url, "SetBaseUrl");

fn ensure_user_settings(lua: &Lua, ctx: &WorldRef) -> mlua::Result<String> {
    if let Some(id) = ctx.borrow().services.get("UserSettings").cloned() {
        return Ok(id);
    }
    let settings =
        world::create_internal_node(lua, ctx, "UserSettings", None, serde_json::Map::new())?;
    let settings_id = world::instance_id(&settings).ok_or_else(|| {
        mlua::Error::RuntimeError("could not create local UserSettings model".into())
    })?;
    if let Value::UserData(userdata) = &settings {
        userdata.set("Name", "GlobalBasicSettings")?;
    }
    let mut defaults = json!({
        "MouseSensitivity":1.0,"GamepadCameraSensitivity":1.0,
        "CameraYInverted":false,"IsUsingCameraYInverted":false,
        "IsUsingGamepadCameraSensitivity":false,"VignetteEnabled":true,
        "VRSmoothRotationEnabled":false,"VRThirdPersonFollowCamEnabled":false,
        "Fullscreen":false,"MasterVolume":1.0
    });
    if matches!(lua.globals().get::<Value>("Enum")?, Value::Nil) {
        super::enums::install(lua)?;
    }
    let enums: mlua::Table = super::enums::enums_table(lua)?;
    for (enum_type, item_name, property) in [
        (
            "ComputerCameraMovementMode",
            "Default",
            "ComputerCameraMovementMode",
        ),
        ("ComputerMovementMode", "Default", "ComputerMovementMode"),
        (
            "TouchCameraMovementMode",
            "Default",
            "TouchCameraMovementMode",
        ),
        ("TouchMovementMode", "Default", "TouchMovementMode"),
        ("ControlMode", "Classic", "ControlMode"),
        ("RotationType", "MovementRelative", "RotationType"),
    ] {
        let enum_items: mlua::AnyUserData = enums.get::<mlua::AnyUserData>(enum_type)?;
        let item: Value = enum_items.get(item_name)?;
        defaults[property] = values::to_json(lua, &item)?;
    }
    let properties = defaults.as_object().cloned().unwrap_or_default();
    let game_settings =
        world::create_internal_node(lua, ctx, "UserGameSettings", Some(&settings_id), properties)?;
    let game_settings_id = world::instance_id(&game_settings).ok_or_else(|| {
        mlua::Error::RuntimeError("could not create local UserGameSettings".into())
    })?;
    if let Value::UserData(userdata) = &game_settings {
        userdata.set("Name", "GameSettings")?;
    }
    let mut world = ctx.borrow_mut();
    world
        .services
        .insert("UserSettings".into(), settings_id.clone());
    world
        .services
        .insert("UserGameSettings".into(), game_settings_id);
    Ok(settings_id)
}

/// Expose the local defaults for settings properties as read-only values.
fn client_setting_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    let value = ctx
        .borrow()
        .nodes
        .get(id)
        .filter(|n| n.class_name == "UserGameSettings")
        .and_then(|n| {
            n.local_overrides
                .get(key)
                .or_else(|| n.properties.get(key))
                .cloned()
        });
    match value {
        Some(value) => values::from_json(lua, &value).map(Some),
        None => Ok(None),
    }
}

fn user_game_settings(ctx: &WorldRef, id: &str) -> mlua::Result<String> {
    if ctx.borrow().nodes.class_name(id) != Some("UserGameSettings") {
        return Err(mlua::Error::RuntimeError(
            "UserGameSettings receiver required".into(),
        ));
    }
    Ok(id.to_owned())
}

fn game_settings_int(_lua: &Lua, ctx: &WorldRef, id: &str, _args: MultiValue) -> mlua::Result<MultiValue> {
    let id = user_game_settings(ctx, id)?;
    let invert = ctx
        .borrow()
        .nodes
        .get(&id)
        .and_then(|n| n.properties.get("CameraYInverted"))
        .and_then(Json::as_bool)
        .unwrap_or(false);
    // A multiplier for the camera's vertical input: 1 normally, -1 inverted
    // (Roblox's CameraInput builds Vector2.new(1, GetCameraYInvertValue());
    // a server answers 1). Extra arguments are ignored, as on Roblox.
    Ok(MultiValue::from_vec(vec![Value::Integer(if invert { -1 } else { 1 })]))
}
fn game_settings_cap(_l: &Lua, _c: &WorldRef, _i: &str, _a: MultiValue) -> mlua::Result<MultiValue> {
    // Headless runtime is uncapped; report the engine's default 60 cap.
    Ok(MultiValue::from_vec(vec![Value::Integer(60)]))
}
fn game_settings_true(lua: &Lua, _c: &WorldRef, _i: &str, _a: MultiValue) -> mlua::Result<MultiValue> {
    let _ = lua;
    Ok(MultiValue::from_vec(vec![Value::Boolean(true)]))
}
fn game_settings_false(_l: &Lua, _c: &WorldRef, _i: &str, _a: MultiValue) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![Value::Boolean(false)]))
}
/// Roblox (checked on a server): false for an onboarding this client never finished
/// (a desktop client has not done the touch "DynamicThumbstick" one); the id is
/// required ("Argument 1 missing or nil").
fn game_settings_onboarding(_l: &Lua, _c: &WorldRef, _i: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    if matches!(args.front(), None | Some(Value::Nil)) {
        return Err(mlua::Error::RuntimeError("Argument 1 missing or nil".into()));
    }
    Ok(MultiValue::from_vec(vec![Value::Boolean(false)]))
}
fn game_settings_fullscreen(_l: &Lua, _c: &WorldRef, _i: &str, _a: MultiValue) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![Value::Boolean(false)]))
}
fn game_settings_noop(_l: &Lua, _c: &WorldRef, _i: &str, _a: MultiValue) -> mlua::Result<MultiValue> {
    Ok(MultiValue::new())
}

fn client_setting_setter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    value: Value,
) -> mlua::Result<bool> {
    let node = ctx.borrow().nodes.get(id).cloned();
    let Some(node) = node.filter(|node| node.class_name == "UserGameSettings") else {
        return Ok(false);
    };
    let Some(default) = node
        .local_overrides
        .get(key)
        .or_else(|| node.properties.get(key))
    else {
        return Err(mlua::Error::RuntimeError(format!(
            "property '{key}' is unavailable in this local UserGameSettings fixture"
        )));
    };
    if matches!(
        key,
        "IsUsingCameraYInverted" | "IsUsingGamepadCameraSensitivity"
    ) {
        return Err(mlua::Error::RuntimeError(format!(
            "property '{key}' is read-only"
        )));
    }
    let valid = match default {
        Json::Bool(_) => matches!(value, Value::Boolean(_)),
        Json::Number(_) => matches!(value, Value::Integer(_) | Value::Number(_)),
        Json::Object(object) if object.contains_key("$enum") => {
            let encoded = values::to_json(lua, &value)?;
            encoded.get("$enum").and_then(|entry| entry.get("type"))
                == default.get("$enum").and_then(|entry| entry.get("type"))
        }
        _ => false,
    };
    if !valid {
        return Err(mlua::Error::RuntimeError(format!(
            "invalid value type for UserGameSettings.{key}"
        )));
    }
    if key == "RotationType" {
        // CameraRelative (shift lock, first person) turns the character to the camera.
        let encoded = values::to_json(lua, &value)?;
        let camera_relative = encoded["$enum"]["value"].as_u64() == Some(1)
            || encoded["$enum"]["name"].as_str() == Some("CameraRelative");
        super::movement::humanoid_facing::queue_local(lua, ctx,
            super::movement::humanoid_facing::Override { camera_relative: Some(camera_relative), ..Default::default() })?;
    }
    Ok(false)
}

fn game_settings(lua: &Lua, ctx: &WorldRef, _: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    if !args.is_empty() {
        return Err(mlua::Error::RuntimeError(
            "UserSettings takes no arguments".into(),
        ));
    }
    let id = ensure_user_settings(lua, ctx)?;
    let mut out = MultiValue::new();
    out.push_back(world::instance(lua, ctx, &id)?);
    Ok(out)
}

/// The Roblox client version this session presents: the snapshot's own when it
/// records one, else the version used for the join (or the built-in fallback
/// offline). Never blocks on the network.
fn roblox_version(ctx: &WorldRef) -> String {
    ctx.borrow()
        .snapshot
        .get("runtime_version")
        .and_then(Json::as_str)
        .map(str::to_owned)
        .unwrap_or_else(crate::client_version::known_version)
}

macro_rules! method_wrapper {
    ($name:ident, $target:ident, $method:literal) => {
        fn $name(
            lua: &Lua,
            ctx: &WorldRef,
            id: &str,
            args: MultiValue,
        ) -> mlua::Result<MultiValue> {
            $target(lua, ctx, id, $method, args)
        }
    };
}

method_wrapper!(players_get_players, players, "GetPlayers");
method_wrapper!(players_get_players_lower, players, "getPlayers");
method_wrapper!(players_players, players, "players");
method_wrapper!(players_by_user_id, players, "GetPlayerByUserId");
method_wrapper!(players_from_character, players, "GetPlayerFromCharacter");
method_wrapper!(player_distance, player_method, "DistanceFromCharacter");

/// `Player:Kick(message)` from a client: the local player leaves the game
/// with that message; any other player is Roblox's LocalScript error.
fn player_kick(lua: &Lua, ctx: &WorldRef, id: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    let this = world::instance(lua, ctx, id)?;
    let local: Value = lua.load("return game:GetService('Players').LocalPlayer").eval()?;
    if !lua.load("local a, b = ... return a ~= nil and a == b").call::<bool>((this, local))? {
        return Err(mlua::Error::RuntimeError("Cannot kick a non-local Player from a LocalScript".into()));
    }
    let message = match args.into_iter().next() {
        None | Some(Value::Nil) => String::new(),
        Some(value) => lua.coerce_string(value)?.map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
    };
    crate::session_control::request_kick(message);
    Ok(MultiValue::new())
}
method_wrapper!(player_mouse, player_method, "GetMouse");
method_wrapper!(player_network_ping, player_method, "GetNetworkPing");
method_wrapper!(player_is_friends_with, player_method, "IsFriendsWith");
method_wrapper!(player_is_in_group, player_method, "IsInGroup");
method_wrapper!(player_get_rank_in_group, player_method, "GetRankInGroup");
method_wrapper!(player_get_role_in_group, player_method, "GetRoleInGroup");
method_wrapper!(
    player_has_appearance_loaded,
    player_method,
    "HasAppearanceLoaded"
);
method_wrapper!(
    player_clear_appearance,
    player_method,
    "ClearCharacterAppearance"
);
method_wrapper!(http_json_encode, http_method, "JSONEncode");
method_wrapper!(http_json_decode, http_method, "JSONDecode");
method_wrapper!(http_generate_guid, http_method, "GenerateGUID");
method_wrapper!(http_url_encode, http_method, "UrlEncode");
method_wrapper!(starter_set_core_gui_enabled, starter_gui_method, "SetCoreGuiEnabled");
method_wrapper!(starter_get_core_gui_enabled, starter_gui_method, "GetCoreGuiEnabled");
method_wrapper!(starter_set_core, starter_gui_method, "SetCore");
method_wrapper!(starter_get_core, starter_gui_method, "GetCore");
method_wrapper!(test_service_message, test_service, "Message");
method_wrapper!(run_is_client, run_state, "IsClient");
method_wrapper!(run_is_server, run_state, "IsServer");
method_wrapper!(run_is_studio, run_state, "IsStudio");
method_wrapper!(run_is_edit, run_state, "IsEdit");
method_wrapper!(run_is_run_mode, run_state, "IsRunMode");
method_wrapper!(run_is_running, run_state, "IsRunning");
method_wrapper!(collection_add_tag, collection_method, "AddTag");
method_wrapper!(collection_remove_tag, collection_method, "RemoveTag");
method_wrapper!(collection_has_tag, collection_method, "HasTag");
method_wrapper!(collection_get_tags, collection_method, "GetTags");
method_wrapper!(collection_get_tagged, collection_method, "GetTagged");
method_wrapper!(collection_get_all_tags, collection_method, "GetAllTags");
method_wrapper!(
    collection_added_signal,
    collection_method,
    "GetInstanceAddedSignal"
);
method_wrapper!(
    collection_removed_signal,
    collection_method,
    "GetInstanceRemovedSignal"
);
method_wrapper!(instance_add_tag, instance_tag_method, "AddTag");
method_wrapper!(instance_remove_tag, instance_tag_method, "RemoveTag");
method_wrapper!(instance_has_tag, instance_tag_method, "HasTag");
method_wrapper!(instance_get_tags, instance_tag_method, "GetTags");
method_wrapper!(stats_get_value, stats_item_method, "GetValue");
method_wrapper!(stats_get_value_string, stats_item_method, "GetValueString");
method_wrapper!(log_get_history, log_service_method, "GetLogHistory");
method_wrapper!(log_clear_output, log_service_method, "ClearOutput");
method_wrapper!(
    policy_get_info,
    policy_service_method,
    "GetPolicyInfoForPlayerAsync"
);
method_wrapper!(
    user_get_infos,
    user_service_method,
    "GetUserInfosByUserIdsAsync"
);
method_wrapper!(cas_bind_action, context_action_service_method, "BindAction");
method_wrapper!(
    cas_bind_action_priority,
    context_action_service_method,
    "BindActionAtPriority"
);
method_wrapper!(
    cas_bind_action_types,
    context_action_service_method,
    "BindActionToInputTypes"
);
method_wrapper!(
    cas_unbind_action,
    context_action_service_method,
    "UnbindAction"
);
method_wrapper!(
    cas_unbind_all_actions,
    context_action_service_method,
    "UnbindAllActions"
);
method_wrapper!(
    cas_get_bound_info,
    context_action_service_method,
    "GetBoundActionInfo"
);
method_wrapper!(
    cas_get_all_bound_info,
    context_action_service_method,
    "GetAllBoundActionInfo"
);
method_wrapper!(cas_set_title, context_action_service_method, "SetTitle");
method_wrapper!(
    cas_set_description,
    context_action_service_method,
    "SetDescription"
);
method_wrapper!(cas_set_image, context_action_service_method, "SetImage");
method_wrapper!(
    cas_set_position,
    context_action_service_method,
    "SetPosition"
);
method_wrapper!(cas_get_button, context_action_service_method, "GetButton");
method_wrapper!(selection_get, selection_method, "Get");
method_wrapper!(selection_set, selection_method, "Set");
method_wrapper!(selection_add, selection_method, "Add");
method_wrapper!(selection_remove, selection_method, "Remove");
method_wrapper!(tp_teleport, teleport_service_method, "Teleport");
method_wrapper!(
    tp_teleport_to_instance,
    teleport_service_method,
    "TeleportToPlaceInstance"
);
method_wrapper!(
    tp_teleport_to_private,
    teleport_service_method,
    "TeleportToPrivateServer"
);
method_wrapper!(tp_teleport_async, teleport_service_method, "TeleportAsync");
method_wrapper!(
    tp_teleport_party_async,
    teleport_service_method,
    "TeleportPartyAsync"
);
method_wrapper!(
    tp_get_local_data,
    teleport_service_method,
    "GetLocalPlayerTeleportData"
);
method_wrapper!(
    tp_set_setting,
    teleport_service_method,
    "SetTeleportSetting"
);
method_wrapper!(
    tp_get_setting,
    teleport_service_method,
    "GetTeleportSetting"
);
method_wrapper!(tp_set_gui, teleport_service_method, "SetTeleportGui");
method_wrapper!(tp_get_gui, teleport_service_method, "GetTeleportGui");
method_wrapper!(
    tp_opts_set_data,
    teleport_options_method,
    "SetTeleportData"
);
method_wrapper!(
    tp_opts_get_data,
    teleport_options_method,
    "GetTeleportData"
);
method_wrapper!(ws_server_time_now, workspace_method, "GetServerTimeNow");
/// `PlayerGui:SetTopbarTransparency(n)` / `GetTopbarTransparency()`: deprecated
/// (the topbar has its own look now) but still callable; the value is kept,
/// clamped to 0..1, and read back.
fn playergui_set_topbar_transparency(_: &Lua, ctx: &WorldRef, id: &str, args: MultiValue) -> mlua::Result<MultiValue> {
    let value = match args.front() {
        Some(Value::Integer(n)) => *n as f64,
        Some(Value::Number(n)) => *n,
        None | Some(Value::Nil) => return Err(mlua::Error::RuntimeError("Argument 1 missing or nil".into())),
        Some(_) => return Err(mlua::Error::RuntimeError("Unable to cast value to float".into())),
    };
    let value = if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 };
    world::set_engine_property(ctx, id, "__RoveTopbarTransparency", json!(value), None)?;
    Ok(MultiValue::new())
}
fn playergui_get_topbar_transparency(_: &Lua, ctx: &WorldRef, id: &str, _: MultiValue) -> mlua::Result<MultiValue> {
    let value = world::stored_property(ctx, id, "__RoveTopbarTransparency").and_then(|v| v.as_f64()).unwrap_or(0.5);
    Ok(MultiValue::from_vec(vec![Value::Number(value)]))
}

/// `Workspace:GetPhysicsThrottling()`: the percentage of physics steps run.
/// Rove never throttles physics, which reads 100 (Roblox, checked: an
/// unthrottled place gives 100).
fn ws_physics_throttling(_: &Lua, _: &WorldRef, _: &str, _: MultiValue) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![Value::Integer(100)]))
}
method_wrapper!(ws_real_physics_fps, workspace_method, "GetRealPhysicsFPS");
method_wrapper!(ws_num_awake_parts, workspace_method, "GetNumAwakeParts");
method_wrapper!(
    mps_owns_gamepass,
    marketplace_service_method,
    "UserOwnsGamePassAsync"
);
method_wrapper!(
    mps_player_owns_asset,
    marketplace_service_method,
    "PlayerOwnsAsset"
);
method_wrapper!(
    mps_player_owns_asset_async,
    marketplace_service_method,
    "PlayerOwnsAssetAsync"
);
method_wrapper!(
    mps_player_owns_bundle,
    marketplace_service_method,
    "PlayerOwnsBundle"
);
method_wrapper!(
    mps_player_owns_bundle_async,
    marketplace_service_method,
    "PlayerOwnsBundleAsync"
);
method_wrapper!(
    mps_get_product_info,
    marketplace_service_method,
    "GetProductInfo"
);
method_wrapper!(
    mps_get_product_info_async,
    marketplace_service_method,
    "GetProductInfoAsync"
);
method_wrapper!(
    mps_get_dev_products,
    marketplace_service_method,
    "GetDeveloperProductsAsync"
);
method_wrapper!(
    mps_prompt_purchase,
    marketplace_service_method,
    "PromptPurchase"
);
method_wrapper!(
    mps_prompt_gamepass_purchase,
    marketplace_service_method,
    "PromptGamePassPurchase"
);
method_wrapper!(
    mps_prompt_product_purchase,
    marketplace_service_method,
    "PromptProductPurchase"
);
method_wrapper!(
    mps_prompt_bundle_purchase,
    marketplace_service_method,
    "PromptBundlePurchase"
);
method_wrapper!(
    mps_prompt_premium_purchase,
    marketplace_service_method,
    "PromptPremiumPurchase"
);
method_wrapper!(
    badge_user_has_async,
    badge_service_method,
    "UserHasBadgeAsync"
);
method_wrapper!(badge_user_has, badge_service_method, "UserHasBadge");
method_wrapper!(badge_get_info, badge_service_method, "GetBadgeInfoAsync");
method_wrapper!(group_get_groups, group_service_method, "GetGroupsAsync");
method_wrapper!(group_get_info, group_service_method, "GetGroupInfoAsync");
method_wrapper!(
    lighting_get_minutes,
    lighting_service_method,
    "GetMinutesAfterMidnight"
);
method_wrapper!(
    lighting_get_minutes_lower,
    lighting_service_method,
    "getMinutesAfterMidnight"
);
method_wrapper!(
    lighting_set_minutes,
    lighting_service_method,
    "SetMinutesAfterMidnight"
);
method_wrapper!(
    lighting_set_minutes_lower,
    lighting_service_method,
    "setMinutesAfterMidnight"
);
method_wrapper!(
    lighting_get_sun_dir,
    lighting_service_method,
    "GetSunDirection"
);
method_wrapper!(
    lighting_get_moon_dir,
    lighting_service_method,
    "GetMoonDirection"
);
method_wrapper!(
    lighting_get_moon_phase,
    lighting_service_method,
    "GetMoonPhase"
);
method_wrapper!(chat_filter_async, chat_service_method, "FilterStringAsync");
method_wrapper!(
    chat_filter_broadcast,
    chat_service_method,
    "FilterStringForBroadcast"
);
method_wrapper!(chat_can_user, chat_service_method, "CanUserChatAsync");
method_wrapper!(chat_can_users, chat_service_method, "CanUsersChatAsync");
method_wrapper!(chat_bubble, chat_service_method, "Chat");
method_wrapper!(chat_bubble_local, chat_service_method, "ChatLocal");
method_wrapper!(
    social_can_send_invite,
    social_service_method,
    "CanSendGameInviteAsync"
);
method_wrapper!(
    social_prompt_invite,
    social_service_method,
    "PromptGameInvite"
);
method_wrapper!(
    avatar_search_catalog,
    avatar_editor_service_method,
    "SearchCatalog"
);
method_wrapper!(
    avatar_search_catalog_async,
    avatar_editor_service_method,
    "SearchCatalogAsync"
);
method_wrapper!(
    phys_register_group,
    physics_service_method,
    "RegisterCollisionGroup"
);
method_wrapper!(
    phys_unregister_group,
    physics_service_method,
    "UnregisterCollisionGroup"
);
method_wrapper!(
    phys_rename_group,
    physics_service_method,
    "RenameCollisionGroup"
);
method_wrapper!(
    phys_is_registered,
    physics_service_method,
    "IsCollisionGroupRegistered"
);
method_wrapper!(
    phys_get_registered,
    physics_service_method,
    "GetRegisteredCollisionGroups"
);
method_wrapper!(
    phys_set_collidable,
    physics_service_method,
    "CollisionGroupSetCollidable"
);
method_wrapper!(
    phys_are_collidable,
    physics_service_method,
    "CollisionGroupsAreCollidable"
);
method_wrapper!(
    phys_get_max_groups,
    physics_service_method,
    "GetMaxCollisionGroups"
);
method_wrapper!(dm_bind_to_close, datamodel_method, "BindToClose");
method_wrapper!(dm_get_jobs_info, datamodel_method, "GetJobsInfo");

fn generate_uuid_v4_lowercase() -> mlua::Result<String> {
    let mut bytes = [0u8; 16];
    rove_client_core::entropy::fill(&mut bytes).map_err(|_| {
        mlua::Error::RuntimeError("TeleportService could not read host entropy".into())
    })?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(36);
    for (idx, &byte) in bytes.iter().enumerate() {
        if matches!(idx, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    Ok(out)
}

fn teleport_place_id_arg(value: Option<&Value>, method: &str) -> mlua::Result<i64> {
    match value {
        Some(Value::Integer(n)) if *n > 0 => Ok(*n),
        Some(Value::Number(n))
            if n.is_finite() && *n > 0.0 && n.fract() == 0.0 && *n <= i64::MAX as f64 =>
        {
            Ok(*n as i64)
        }
        _ => Err(mlua::Error::RuntimeError(format!(
            "{method} expects a positive integer placeId"
        ))),
    }
}

fn teleport_bounded_string(
    value: &Value,
    method: &str,
    field: &str,
    max_bytes: usize,
    allow_empty: bool,
) -> mlua::Result<String> {
    let Value::String(raw) = value else {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} expects a string for {field}"
        )));
    };
    let bytes = raw.as_bytes();
    if (!allow_empty && bytes.is_empty()) || bytes.len() > max_bytes || bytes.contains(&0) {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} {field} must be {}UTF-8 up to {max_bytes} bytes without NUL",
            if allow_empty { "" } else { "non-empty " }
        )));
    }
    Ok(raw.to_str()?.to_string())
}

fn teleport_optional_string(
    value: Option<&Value>,
    method: &str,
    field: &str,
) -> mlua::Result<Option<String>> {
    match value {
        None | Some(Value::Nil) => Ok(None),
        Some(other) => {
            teleport_bounded_string(other, method, field, MAX_TELEPORT_STRING_BYTES, true).map(Some)
        }
    }
}

fn teleport_optional_player_arg(
    ctx: &WorldRef,
    value: Option<&Value>,
    method: &str,
) -> mlua::Result<Option<String>> {
    match value {
        None | Some(Value::Nil) => Ok(resolve_teleport_local_player_id(ctx)),
        Some(other) => {
            let Some(pid) = world::instance_id(other) else {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects a Player Instance or nil"
                )));
            };
            if !world::instance_belongs_to(other, ctx) || !ctx.borrow().nodes.contains_key(&pid) {
                return Err(mlua::Error::RuntimeError(
                    "player belongs to a different world".into(),
                ));
            }
            if !world::is_a(ctx, &pid, "Player") || !ctx.borrow().nodes.is_live(&pid) {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects a live Player Instance"
                )));
            }
            Ok(Some(pid))
        }
    }
}

fn teleport_players_table_arg(
    ctx: &WorldRef,
    value: &Value,
    method: &str,
) -> mlua::Result<Vec<String>> {
    let Value::Table(table) = value else {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} expects an array table of Players"
        )));
    };
    let mut pair_count = 0usize;
    for pair in table.pairs::<Value, Value>() {
        let (k, _) = pair?;
        pair_count += 1;
        if pair_count > MAX_TELEPORT_PLAYERS {
            return Err(mlua::Error::RuntimeError(format!(
                "{method} accepts at most {MAX_TELEPORT_PLAYERS} Players"
            )));
        }
        let valid_index = match k {
            Value::Integer(idx) => idx >= 1,
            Value::Number(idx) => idx.is_finite() && idx >= 1.0 && idx.fract() == 0.0,
            _ => false,
        };
        if !valid_index {
            return Err(mlua::Error::RuntimeError(format!(
                "{method} expects a 1-indexed array table of Players"
            )));
        }
    }
    let mut ids = Vec::with_capacity(pair_count);
    for idx in 1..=pair_count {
        let item: Value = table.raw_get(idx)?;
        let Some(pid) = world::instance_id(&item) else {
            return Err(mlua::Error::RuntimeError(format!(
                "{method} expects a contiguous 1-indexed array table of live Players"
            )));
        };
        if !world::instance_belongs_to(&item, ctx) || !ctx.borrow().nodes.contains_key(&pid) {
            return Err(mlua::Error::RuntimeError(
                "player belongs to a different world".into(),
            ));
        }
        if !world::is_a(ctx, &pid, "Player") || !ctx.borrow().nodes.is_live(&pid) {
            return Err(mlua::Error::RuntimeError(format!(
                "{method} expects live Player Instances"
            )));
        }
        ids.push(pid);
    }
    Ok(ids)
}

fn teleport_optional_gui_arg(
    ctx: &WorldRef,
    value: Option<&Value>,
    method: &str,
) -> mlua::Result<Option<String>> {
    match value {
        None | Some(Value::Nil) => Ok(None),
        Some(other) => {
            let Some(gui_id) = world::instance_id(other) else {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects an Instance or nil"
                )));
            };
            if !world::instance_belongs_to(other, ctx) || !ctx.borrow().nodes.contains_key(&gui_id)
            {
                return Err(mlua::Error::RuntimeError(
                    "loading GUI belongs to a different world".into(),
                ));
            }
            if !ctx.borrow().nodes.is_live(&gui_id) {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} requires a live Instance"
                )));
            }
            Ok(Some(gui_id))
        }
    }
}

fn encode_teleport_data(lua: &Lua, value: &Value, method: &str) -> mlua::Result<Json> {
    let encoded = values::json_encode_value(lua, value)?;
    let raw_len = serde_json::to_vec(&encoded)
        .map_err(mlua::Error::external)?
        .len();
    if raw_len > MAX_TELEPORT_DATA_BYTES {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} teleportData exceeds {} bytes",
            MAX_TELEPORT_DATA_BYTES
        )));
    }
    Ok(encoded)
}

fn resolve_teleport_local_player_id(ctx: &WorldRef) -> Option<String> {
    if let Some(id) = local_player_id(ctx) {
        return Some(id);
    }
    let players_id = {
        let world = ctx.borrow();
        world
            .services
            .get("Players")
            .cloned()
            .or_else(|| world.nodes.first_live_id_of_class("Players"))
    }?;
    let lp_id = world::get_property(ctx, &players_id, "LocalPlayer")
        .ok()
        .and_then(|v| v.get("$ref").and_then(Json::as_str).map(ToOwned::to_owned))?;
    let world = ctx.borrow();
    (world.nodes.class_name(&lp_id) == Some("Player") && world.nodes.is_live(&lp_id))
        .then_some(lp_id)
}

fn record_teleport_request_and_notify(
    lua: &Lua,
    ctx: &WorldRef,
    place_id: i64,
    spawn_name: Option<&str>,
    request: Json,
) -> mlua::Result<()> {
    {
        let mut world = ctx.borrow_mut();
        let entry = world
            .effects
            .entry("teleport_requests")
            .or_insert_with(|| Json::Array(Vec::new()));
        let list = entry.as_array_mut().ok_or_else(|| {
            mlua::Error::RuntimeError("teleport_requests effect list is invalid".into())
        })?;
        while list.len() >= MAX_TELEPORT_REQUESTS {
            list.remove(0);
        }
        list.push(request);
    }
    if let Some(lp_id) = resolve_teleport_local_player_id(ctx) {
        if lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
            let can_fire = super::signals::has_receivers(lua, ctx, &lp_id, "OnTeleport")?
                && lua.app_data_ref::<super::scheduler::SchedulerRef>().is_some();
            if can_fire {
                ensure_enums(lua)?;
                let started = super::enums::enum_item(lua, "TeleportState", "Started")?;
                let spawn_text = spawn_name.unwrap_or("");
                super::signals::fire(
                    lua,
                    ctx,
                    &lp_id,
                    "OnTeleport",
                    MultiValue::from_vec(vec![
                        Value::UserData(started),
                        Value::Integer(place_id),
                        Value::String(lua.create_string(spawn_text)?),
                    ]),
                )?;
            }
        }
    }
    Ok(())
}

fn teleport_service_is_live(ctx: &WorldRef, id: &str) -> bool {
    let world = ctx.borrow();
    world.nodes.class_name(id) == Some("TeleportService") && world.nodes.is_live(id)
}

fn teleport_options_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("TeleportOptions") || !world.nodes.is_live(id) {
            return Err(expected("TeleportOptions", method));
        }
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "SetTeleportData" => {
            if values.len() > 1 {
                return Err(mlua::Error::RuntimeError(
                    "TeleportOptions:SetTeleportData accepts at most one argument".into(),
                ));
            }
            match values.first() {
                None | Some(Value::Nil) => {
                    with_teleport_service_state(lua, ctx, |state| {
                        state.options_data.remove(id);
                    });
                }
                Some(data_val) => {
                    let encoded =
                        encode_teleport_data(lua, data_val, "TeleportOptions:SetTeleportData")?;
                    with_teleport_service_state(lua, ctx, |state| -> mlua::Result<()> {
                        {
                            let world = ctx.borrow();
                            state.options_data.retain(|oid, _| world.nodes.is_live(oid));
                        }
                        if !state.options_data.contains_key(id)
                            && state.options_data.len() >= MAX_TELEPORT_OPTIONS_DATA
                        {
                            return Err(mlua::Error::RuntimeError(format!(
                                "TeleportOptions data limit ({MAX_TELEPORT_OPTIONS_DATA}) exceeded"
                            )));
                        }
                        state.options_data.insert(id.to_owned(), encoded);
                        Ok(())
                    })?;
                }
            }
        }
        "GetTeleportData" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "TeleportOptions:GetTeleportData takes no arguments".into(),
                ));
            }
            let stored = with_teleport_service_state(lua, ctx, |state| {
                state.options_data.get(id).cloned()
            });
            match stored {
                Some(json_val) => out.push_back(values::from_json(lua, &json_val)?),
                None => out.push_back(Value::Nil),
            }
        }
        _ => return Err(expected("TeleportOptions", method)),
    }
    Ok(out)
}

fn teleport_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !teleport_service_is_live(ctx, id) {
        return Err(expected("TeleportService", method));
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "Teleport" => {
            if values.is_empty() || values.len() > 4 {
                return Err(mlua::Error::RuntimeError(
                    "Teleport expects (placeId, player?, teleportData?, customLoadingScreen?)"
                        .into(),
                ));
            }
            let place_id = teleport_place_id_arg(values.first(), "Teleport")?;
            let player_id = teleport_optional_player_arg(ctx, values.get(1), "Teleport")?;
            let tp_data = match values.get(2) {
                None | Some(Value::Nil) => None,
                Some(v) => Some(encode_teleport_data(lua, v, "Teleport")?),
            };
            let loading_gui = teleport_optional_gui_arg(ctx, values.get(3), "Teleport")?;
            if let Some(ref data) = tp_data {
                with_teleport_service_state(lua, ctx, |state| {
                    state.local_teleport_data = Some(data.clone());
                });
            }
            let req = json!({
                "kind": "Teleport",
                "place_id": place_id,
                "job_id": Json::Null,
                "player_id": player_id,
                "spawn_name": "",
                "teleport_data": tp_data,
                "custom_loading_screen": loading_gui,
            });
            record_teleport_request_and_notify(lua, ctx, place_id, None, req)?;
        }
        "TeleportToPlaceInstance" => {
            if values.len() < 2 || values.len() > 6 {
                return Err(mlua::Error::RuntimeError(
                    "TeleportToPlaceInstance expects (placeId, instanceId, player?, spawnName?, teleportData?, customLoadingScreen?)"
                        .into(),
                ));
            }
            let place_id = teleport_place_id_arg(values.first(), "TeleportToPlaceInstance")?;
            let job_id = teleport_bounded_string(
                &values[1],
                "TeleportToPlaceInstance",
                "instanceId",
                MAX_TELEPORT_STRING_BYTES,
                false,
            )?;
            let player_id =
                teleport_optional_player_arg(ctx, values.get(2), "TeleportToPlaceInstance")?;
            let spawn_name =
                teleport_optional_string(values.get(3), "TeleportToPlaceInstance", "spawnName")?;
            let tp_data = match values.get(4) {
                None | Some(Value::Nil) => None,
                Some(v) => Some(encode_teleport_data(lua, v, "TeleportToPlaceInstance")?),
            };
            let loading_gui =
                teleport_optional_gui_arg(ctx, values.get(5), "TeleportToPlaceInstance")?;
            if let Some(ref data) = tp_data {
                with_teleport_service_state(lua, ctx, |state| {
                    state.local_teleport_data = Some(data.clone());
                });
            }
            let req = json!({
                "kind": "TeleportToPlaceInstance",
                "place_id": place_id,
                "job_id": job_id,
                "player_id": player_id,
                "spawn_name": spawn_name.as_deref().unwrap_or(""),
                "teleport_data": tp_data,
                "custom_loading_screen": loading_gui,
            });
            record_teleport_request_and_notify(
                lua,
                ctx,
                place_id,
                spawn_name.as_deref(),
                req,
            )?;
        }
        "TeleportToPrivateServer" => {
            if values.len() < 3 || values.len() > 6 {
                return Err(mlua::Error::RuntimeError(
                    "TeleportToPrivateServer expects (placeId, reservedServerAccessCode, players, spawnName?, teleportData?, customLoadingScreen?)"
                        .into(),
                ));
            }
            let place_id = teleport_place_id_arg(values.first(), "TeleportToPrivateServer")?;
            let access_code = teleport_bounded_string(
                &values[1],
                "TeleportToPrivateServer",
                "reservedServerAccessCode",
                MAX_TELEPORT_STRING_BYTES,
                false,
            )?;
            let player_ids =
                teleport_players_table_arg(ctx, &values[2], "TeleportToPrivateServer")?;
            let spawn_name =
                teleport_optional_string(values.get(3), "TeleportToPrivateServer", "spawnName")?;
            let tp_data = match values.get(4) {
                None | Some(Value::Nil) => None,
                Some(v) => Some(encode_teleport_data(lua, v, "TeleportToPrivateServer")?),
            };
            let loading_gui =
                teleport_optional_gui_arg(ctx, values.get(5), "TeleportToPrivateServer")?;
            if let Some(ref data) = tp_data {
                with_teleport_service_state(lua, ctx, |state| {
                    state.local_teleport_data = Some(data.clone());
                });
            }
            let req = json!({
                "kind": "TeleportToPrivateServer",
                "place_id": place_id,
                "job_id": Json::Null,
                "reserved_server_access_code": access_code,
                "player_ids": player_ids,
                "spawn_name": spawn_name.as_deref().unwrap_or(""),
                "teleport_data": tp_data,
                "custom_loading_screen": loading_gui,
            });
            record_teleport_request_and_notify(
                lua,
                ctx,
                place_id,
                spawn_name.as_deref(),
                req,
            )?;
        }
        "TeleportAsync" => {
            if values.is_empty() || values.len() > 3 {
                return Err(mlua::Error::RuntimeError(
                    "TeleportAsync expects (placeId, players?, teleportOptions?)".into(),
                ));
            }
            let place_id = teleport_place_id_arg(values.first(), "TeleportAsync")?;
            let player_ids = match values.get(1) {
                None | Some(Value::Nil) => resolve_teleport_local_player_id(ctx)
                    .into_iter()
                    .collect::<Vec<_>>(),
                Some(tbl) => teleport_players_table_arg(ctx, tbl, "TeleportAsync")?,
            };
            let (server_instance_id, mut access_code, mut private_server_id, should_reserve, tp_data) =
                match values.get(2) {
                    None | Some(Value::Nil) => {
                        (String::new(), String::new(), String::new(), false, None)
                    }
                    Some(opts_val) => {
                        let Some(opts_id) = world::instance_id(opts_val) else {
                            return Err(mlua::Error::RuntimeError(
                                "TeleportAsync expects a TeleportOptions Instance or nil".into(),
                            ));
                        };
                        if !world::instance_belongs_to(opts_val, ctx)
                            || !ctx.borrow().nodes.contains_key(&opts_id)
                        {
                            return Err(mlua::Error::RuntimeError(
                                "TeleportOptions belongs to a different world".into(),
                            ));
                        }
                        {
                            let world = ctx.borrow();
                            if world.nodes.class_name(&opts_id) != Some("TeleportOptions")
                                || !world.nodes.is_live(&opts_id)
                            {
                                return Err(mlua::Error::RuntimeError(
                                    "TeleportAsync expects a live TeleportOptions Instance".into(),
                                ));
                            }
                        }
                        let srv_id = world::get_property(ctx, &opts_id, "ServerInstanceId")
                            .ok()
                            .and_then(|v| v.as_str().map(ToOwned::to_owned))
                            .unwrap_or_default();
                        let code = world::get_property(ctx, &opts_id, "ReservedServerAccessCode")
                            .ok()
                            .and_then(|v| v.as_str().map(ToOwned::to_owned))
                            .unwrap_or_default();
                        let res_id = world::get_property(ctx, &opts_id, "ReservedServerId")
                            .ok()
                            .and_then(|v| v.as_str().map(ToOwned::to_owned))
                            .unwrap_or_default();
                        let reserve = world::get_property(ctx, &opts_id, "ShouldReserveServer")
                            .ok()
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let data = with_teleport_service_state(lua, ctx, |state| {
                            state.options_data.get(&opts_id).cloned()
                        });
                        (srv_id, code, res_id, reserve, data)
                    }
                };
            if should_reserve || !access_code.is_empty() {
                if private_server_id.is_empty() {
                    private_server_id = generate_uuid_v4_lowercase()?;
                }
                if access_code.is_empty() {
                    access_code = generate_uuid_v4_lowercase()?;
                }
            }
            if let Some(ref data) = tp_data {
                with_teleport_service_state(lua, ctx, |state| {
                    state.local_teleport_data = Some(data.clone());
                });
            }
            let job_id_json = if server_instance_id.is_empty() {
                Json::Null
            } else {
                Json::String(server_instance_id)
            };
            let req = json!({
                "kind": "TeleportAsync",
                "place_id": place_id,
                "job_id": job_id_json,
                "player_ids": player_ids,
                "should_reserve_server": should_reserve,
                "private_server_id": &private_server_id,
                "reserved_server_access_code": &access_code,
                "teleport_data": tp_data,
            });
            record_teleport_request_and_notify(lua, ctx, place_id, None, req)?;
            let result_tbl = lua.create_table_with_capacity(0, 2)?;
            result_tbl.raw_set("PrivateServerId", private_server_id.as_str())?;
            result_tbl.raw_set("ReservedServerAccessCode", access_code.as_str())?;
            out.push_back(Value::Table(result_tbl));
        }
        "TeleportPartyAsync" => {
            if values.len() < 2 || values.len() > 4 {
                return Err(mlua::Error::RuntimeError(
                    "TeleportPartyAsync expects (placeId, players, teleportData?, customLoadingScreen?)"
                        .into(),
                ));
            }
            let place_id = teleport_place_id_arg(values.first(), "TeleportPartyAsync")?;
            let player_ids = teleport_players_table_arg(ctx, &values[1], "TeleportPartyAsync")?;
            let tp_data = match values.get(2) {
                None | Some(Value::Nil) => None,
                Some(v) => Some(encode_teleport_data(lua, v, "TeleportPartyAsync")?),
            };
            let loading_gui =
                teleport_optional_gui_arg(ctx, values.get(3), "TeleportPartyAsync")?;
            if let Some(ref data) = tp_data {
                with_teleport_service_state(lua, ctx, |state| {
                    state.local_teleport_data = Some(data.clone());
                });
            }
            let job_id = generate_uuid_v4_lowercase()?;
            let req = json!({
                "kind": "TeleportPartyAsync",
                "place_id": place_id,
                "job_id": &job_id,
                "player_ids": player_ids,
                "teleport_data": tp_data,
                "custom_loading_screen": loading_gui,
            });
            record_teleport_request_and_notify(lua, ctx, place_id, None, req)?;
            out.push_back(Value::String(lua.create_string(&job_id)?));
        }
        "GetLocalPlayerTeleportData" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetLocalPlayerTeleportData takes no arguments".into(),
                ));
            }
            let stored = with_teleport_service_state(lua, ctx, |state| {
                state.local_teleport_data.clone()
            })
            .or_else(|| {
                ctx.borrow()
                    .snapshot
                    .get("teleport_data")
                    .filter(|v| !v.is_null())
                    .cloned()
            });
            match stored {
                Some(json_val) => out.push_back(values::from_json(lua, &json_val)?),
                None => out.push_back(Value::Nil),
            }
        }
        "SetTeleportSetting" => {
            if values.is_empty() || values.len() > 2 {
                return Err(mlua::Error::RuntimeError(
                    "SetTeleportSetting expects (key, value)".into(),
                ));
            }
            let key = teleport_bounded_string(
                &values[0],
                "SetTeleportSetting",
                "key",
                MAX_TELEPORT_KEY_BYTES,
                false,
            )?;
            match values.get(1) {
                None | Some(Value::Nil) => {
                    with_teleport_service_state(lua, ctx, |state| {
                        state.settings.remove(&key);
                        if state.settings.is_empty() && state.settings.capacity() > 16 {
                            state.settings.shrink_to(0);
                        }
                    });
                }
                Some(val) => {
                    let encoded = encode_teleport_data(lua, val, "SetTeleportSetting")?;
                    with_teleport_service_state(lua, ctx, |state| -> mlua::Result<()> {
                        if !state.settings.contains_key(&key)
                            && state.settings.len() >= MAX_TELEPORT_SETTINGS
                        {
                            return Err(mlua::Error::RuntimeError(format!(
                                "TeleportService setting limit ({MAX_TELEPORT_SETTINGS}) exceeded"
                            )));
                        }
                        state.settings.insert(key, encoded);
                        Ok(())
                    })?;
                }
            }
        }
        "GetTeleportSetting" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "GetTeleportSetting expects one key string".into(),
                ));
            }
            let key = teleport_bounded_string(
                &values[0],
                "GetTeleportSetting",
                "key",
                MAX_TELEPORT_KEY_BYTES,
                false,
            )?;
            let stored = with_teleport_service_state(lua, ctx, |state| {
                state.settings.get(&key).cloned()
            });
            match stored {
                Some(json_val) => out.push_back(values::from_json(lua, &json_val)?),
                None => out.push_back(Value::Nil),
            }
        }
        "SetTeleportGui" => {
            if values.len() > 1 {
                return Err(mlua::Error::RuntimeError(
                    "SetTeleportGui accepts at most one Instance or nil".into(),
                ));
            }
            let gui_id = teleport_optional_gui_arg(ctx, values.first(), "SetTeleportGui")?;
            with_teleport_service_state(lua, ctx, |state| {
                state.teleport_gui = gui_id;
            });
        }
        "GetTeleportGui" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetTeleportGui takes no arguments".into(),
                ));
            }
            let gui_id = with_teleport_service_state(lua, ctx, |state| state.teleport_gui.clone());
            if let Some(gid) = gui_id {
                if ctx.borrow().nodes.is_live(&gid) {
                    out.push_back(world::instance(lua, ctx, &gid)?);
                    return Ok(out);
                }
                with_teleport_service_state(lua, ctx, |state| {
                    state.teleport_gui = None;
                });
            }
            out.push_back(Value::Nil);
        }
        _ => return Err(expected("TeleportService", method)),
    }
    Ok(out)
}

fn teleport_service_signal_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    if !teleport_service_is_live(ctx, id) {
        return Ok(None);
    }
    match key {
        "TeleportInitFailed" | "LocalPlayerArrivedFromTeleport" => {
            super::signals::signal(lua, ctx, id, key).map(Some)
        }
        _ => Ok(None),
    }
}

fn teleport_service_readonly_setter(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    _value: Value,
) -> mlua::Result<bool> {
    if ctx.borrow().nodes.class_name(id) == Some("TeleportService") {
        return Err(mlua::Error::RuntimeError(format!(
            "property '{key}' is read-only"
        )));
    }
    Ok(false)
}

fn workspace_is_live(ctx: &WorldRef, id: &str) -> bool {
    let world = ctx.borrow();
    world.nodes.class_name(id) == Some("Workspace") && world.nodes.is_live(id)
}

/// Stats.InstanceCount and Stats.PrimitivesCount from the world this client holds.
/// Roblox (checked on a server): InstanceCount counts the instances in memory (4844 in
/// a baseplate place) and PrimitivesCount the parts in the Workspace (3 there:
/// Baseplate, SpawnLocation and Terrain); a constant 0 never happens in a game.
fn stats_count_getter(_lua: &Lua, ctx: &WorldRef, id: &str, key: &str) -> mlua::Result<Option<Value>> {
    let world = ctx.borrow();
    if world.nodes.class_name(id) != Some("Stats") {
        return Ok(None);
    }
    let count = match key {
        "InstanceCount" => world
            .nodes
            .matching_class_ids(|_| true)
            .filter(|node| world.nodes.is_live(node))
            .count(),
        "PrimitivesCount" => {
            let Some(workspace) = world.services.get("Workspace").cloned() else {
                return Ok(Some(Value::Integer(0)));
            };
            world
                .nodes
                .matching_class_ids(|cls| crate::engine_classes::static_class_is_a(cls, "BasePart"))
                .take(MAX_AWAKE_SCAN_NODES)
                .filter(|part| world.nodes.is_live(part) && is_live_descendant_of(&world, part, &workspace))
                .count()
        }
        _ => return Ok(None),
    };
    Ok(Some(Value::Integer(count as i64)))
}

fn is_live_descendant_of(world: &world::World, node_id: &str, ancestor_id: &str) -> bool {
    let mut current = world.nodes.live_parent(node_id);
    let mut hops = 0usize;
    while let Some(pid) = current {
        if pid == ancestor_id {
            return true;
        }
        hops += 1;
        if hops > 128 {
            return false;
        }
        current = world.nodes.live_parent(&pid);
    }
    false
}

fn workspace_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !workspace_is_live(ctx, id) {
        return Err(expected("Workspace", method));
    }
    if !args.is_empty() {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} takes no arguments"
        )));
    }
    let mut out = MultiValue::new();
    match method {
        "GetServerTimeNow" => {
            let now_secs = with_workspace_runtime_state(lua, ctx, |state| {
                let candidate = state.base_epoch_secs + state.base_instant.elapsed().as_secs_f64();
                let next = if candidate > state.last_server_time {
                    candidate
                } else {
                    state.last_server_time
                };
                state.last_server_time = next;
                next
            });
            out.push_back(Value::Number(now_secs));
        }
        "GetRealPhysicsFPS" => {
            let fps_fn = with_workspace_runtime_state(lua, ctx, |state| state.fps_getter.clone());
            let fps = fps_fn
                .and_then(|func| func.call::<f64>(()).ok())
                .filter(|&cap| cap.is_finite() && cap > 0.0)
                .unwrap_or(60.0);
            out.push_back(Value::Number(fps));
        }
        "GetNumAwakeParts" => {
            let count = {
                let world_ref = ctx.borrow();
                let mut awake = 0i64;
                for part_id in world_ref
                    .nodes
                    .matching_class_ids(|cls| {
                        cls != "Terrain" && crate::engine_classes::static_class_is_a(cls, "BasePart")
                    })
                    .take(MAX_AWAKE_SCAN_NODES)
                {
                    if !world_ref.nodes.is_live(part_id)
                        || !is_live_descendant_of(&world_ref, part_id, id)
                    {
                        continue;
                    }
                    if let Ok(Json::Bool(false)) =
                        world::get_property_from_world(&world_ref, part_id, "Anchored")
                    {
                        awake += 1;
                    }
                }
                awake
            };
            out.push_back(Value::Integer(count));
        }
        _ => return Err(expected("Workspace", method)),
    }
    Ok(out)
}

fn workspace_property_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    if !workspace_is_live(ctx, id) {
        return Ok(None);
    }
    match key {
        "DistributedGameTime" => {
            if let Ok(val) = world::get_property(ctx, id, "DistributedGameTime") {
                if let Some(num) = val.as_f64().filter(|n| n.is_finite()) {
                    return Ok(Some(Value::Number(num)));
                }
            }
            let elapsed = with_workspace_runtime_state(lua, ctx, |state| {
                state.base_instant.elapsed().as_secs_f64()
            });
            Ok(Some(Value::Number(elapsed)))
        }
        "FallenPartsDestroyHeight" => {
            if let Ok(val) = world::get_property(ctx, id, "FallenPartsDestroyHeight") {
                if let Some(num) = val.as_f64().filter(|n| n.is_finite()) {
                    return Ok(Some(Value::Number(num)));
                }
            }
            Ok(Some(Value::Number(-500.0)))
        }
        _ => Ok(None),
    }
}

fn workspace_property_setter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    value: Value,
) -> mlua::Result<bool> {
    if !workspace_is_live(ctx, id) {
        return Ok(false);
    }
    match key {
        "FallenPartsDestroyHeight" | "DistributedGameTime" => {
            let num = match value {
                Value::Integer(n) => n as f64,
                Value::Number(n) => n,
                _ => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "Workspace.{key} must be a finite number"
                    )))
                }
            };
            if !num.is_finite() {
                return Err(mlua::Error::RuntimeError(format!(
                    "Workspace.{key} must be a finite number"
                )));
            }
            let prev = match key {
                "FallenPartsDestroyHeight" => world::get_property(ctx, id, key)
                    .ok()
                    .and_then(|v| v.as_f64())
                    .unwrap_or(-500.0),
                _ => world::get_property(ctx, id, key)
                    .ok()
                    .and_then(|v| v.as_f64())
                    .unwrap_or(f64::NAN),
            };
            world::set_engine_property(ctx, id, key, json!(num), None)?;
            if (prev.is_nan() || (prev - num).abs() > f64::EPSILON)
                && lua.app_data_ref::<super::signals::SignalHubRef>().is_some()
            {
                world::emit_property_changed_direct(lua, ctx, id, key)?;
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn datamodel_is_loaded(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    let world = ctx.borrow();
    if world.nodes.class_name(id) != Some("DataModel") || world.nodes.parent(id) != Some(None) {
        return Err(mlua::Error::RuntimeError(
            "IsLoaded requires DataModel".into(),
        ));
    }
    if !args.is_empty() {
        return Err(mlua::Error::RuntimeError(
            "IsLoaded takes no arguments".into(),
        ));
    }
    let loaded = world
        .snapshot
        .get("initial_replication_complete")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let mut out = MultiValue::new();
    out.push_back(Value::Boolean(loaded));
    Ok(out)
}

fn with_marketplace_service_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut MarketplaceServiceState) -> R,
) -> R {
    if lua.app_data_ref::<MarketplaceServiceStates>().is_none() {
        lua.set_app_data(MarketplaceServiceStates::default());
    }
    let states = lua
        .app_data_ref::<MarketplaceServiceStates>()
        .expect("MarketplaceService state installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, MarketplaceServiceState::default()));
    f(state)
}

/// Set or clear a per-VM `MarketplaceService:UserOwnsGamePassAsync` override.
/// Pass `user_id = None` to apply the override across all userIds in this VM.
pub fn set_marketplace_gamepass_override(
    lua: &Lua,
    ctx: &WorldRef,
    user_id: Option<i64>,
    game_pass_id: i64,
    owned: Option<bool>,
) -> mlua::Result<()> {
    with_marketplace_service_state(lua, ctx, |state| {
        match (user_id, owned) {
            (Some(uid), Some(flag)) => {
                if !state.user_gamepasses.contains_key(&(uid, game_pass_id))
                    && state.user_gamepasses.len() >= MAX_MARKETPLACE_OVERRIDES
                {
                    return Err(mlua::Error::RuntimeError(format!(
                        "MarketplaceService override limit ({MAX_MARKETPLACE_OVERRIDES}) exceeded"
                    )));
                }
                state.user_gamepasses.insert((uid, game_pass_id), flag);
            }
            (Some(uid), None) => {
                state.user_gamepasses.remove(&(uid, game_pass_id));
            }
            (None, Some(flag)) => {
                if !state.wildcard_gamepasses.contains_key(&game_pass_id)
                    && state.wildcard_gamepasses.len() >= MAX_MARKETPLACE_OVERRIDES
                {
                    return Err(mlua::Error::RuntimeError(format!(
                        "MarketplaceService override limit ({MAX_MARKETPLACE_OVERRIDES}) exceeded"
                    )));
                }
                state.wildcard_gamepasses.insert(game_pass_id, flag);
            }
            (None, None) => {
                state.wildcard_gamepasses.remove(&game_pass_id);
            }
        }
        Ok(())
    })
}

fn with_datamodel_runtime_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut DataModelRuntimeState) -> R,
) -> R {
    if lua.app_data_ref::<DataModelRuntimeStates>().is_none() {
        lua.set_app_data(DataModelRuntimeStates::default());
    }
    let states = lua
        .app_data_ref::<DataModelRuntimeStates>()
        .expect("DataModelRuntimeState installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, DataModelRuntimeState::default()));
    f(state)
}

/// Invoke all callbacks registered via `game:BindToClose(fn)` in registration order.
pub fn run_close_callbacks(lua: &Lua, ctx: &WorldRef) -> mlua::Result<usize> {
    let callbacks = with_datamodel_runtime_state(lua, ctx, |state| state.close_callbacks.clone());
    let count = callbacks.len();
    for callback in callbacks {
        callback.call::<()>(())?;
    }
    Ok(count)
}

fn with_physics_service_state<R>(
    lua: &Lua,
    ctx: &WorldRef,
    f: impl FnOnce(&mut PhysicsServiceState) -> R,
) -> R {
    if lua.app_data_ref::<PhysicsServiceStates>().is_none() {
        lua.set_app_data(PhysicsServiceStates::default());
    }
    let states = lua
        .app_data_ref::<PhysicsServiceStates>()
        .expect("PhysicsServiceState installed")
        .clone();
    let mut states = states.borrow_mut();
    states.retain(|_, (world, _)| world.strong_count() > 0);
    let key = world_key(ctx);
    let weak = Rc::downgrade(ctx);
    let replace = states
        .get(&key)
        .is_some_and(|(stored, _)| !Weak::ptr_eq(stored, &weak));
    if replace {
        states.remove(&key);
    }
    let (_, state) = states
        .entry(key)
        .or_insert_with(|| (weak, PhysicsServiceState::default()));
    f(state)
}

fn service_is_live(ctx: &WorldRef, id: &str, expected_class: &str) -> bool {
    let world = ctx.borrow();
    world.nodes.class_name(id) == Some(expected_class) && world.nodes.is_live(id)
}

fn fire_service_signal(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    signal_name: &str,
    args: MultiValue,
) -> mlua::Result<()> {
    if lua.app_data_ref::<super::signals::SignalHubRef>().is_some()
        && (lua.app_data_ref::<super::scheduler::SchedulerRef>().is_some()
            || !super::signals::has_receivers(lua, ctx, id, signal_name)?)
    {
        super::signals::fire(lua, ctx, id, signal_name, args)?;
    }
    Ok(())
}

fn service_i64_arg(value: Option<&Value>, method: &str, label: &str) -> mlua::Result<i64> {
    match value {
        Some(Value::Integer(n)) => Ok(*n),
        Some(Value::Number(n))
            if n.is_finite()
                && n.fract() == 0.0
                && *n >= (i64::MIN as f64)
                && *n <= (i64::MAX as f64) =>
        {
            Ok(*n as i64)
        }
        _ => Err(mlua::Error::RuntimeError(format!(
            "{method} expects an integer for {label}"
        ))),
    }
}

fn nonnegative_i64_arg(value: Option<&Value>, method: &str, label: &str) -> mlua::Result<i64> {
    let n = service_i64_arg(value, method, label)?;
    if n < 0 {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} expects a non-negative integer for {label}"
        )));
    }
    Ok(n)
}

fn live_player_arg(ctx: &WorldRef, value: Option<&Value>, method: &str) -> mlua::Result<String> {
    // Roblox's messages (checked on a server with PromptPurchase,
    // PromptProductPurchase and PromptGamePassPurchase).
    let not_player = || mlua::Error::RuntimeError(format!("MarketplaceService:{method}(): player should be of type Player."));
    let Some(val) = value else {
        return Err(mlua::Error::RuntimeError("Argument 1 missing or nil".into()));
    };
    if matches!(val, Value::Nil) {
        return Err(not_player());
    }
    let Some(pid) = world::instance_id(val) else {
        return Err(mlua::Error::RuntimeError("Unable to cast value to Object".into()));
    };
    if !world::instance_belongs_to(val, ctx) || !ctx.borrow().nodes.contains_key(&pid) {
        return Err(mlua::Error::RuntimeError(
            "Player belongs to a different world".into(),
        ));
    }
    if !world::is_a(ctx, &pid, "Player") || !ctx.borrow().nodes.is_live(&pid) {
        return Err(not_player());
    }
    Ok(pid)
}

fn optional_live_player_arg(
    ctx: &WorldRef,
    value: Option<&Value>,
    method: &str,
) -> mlua::Result<Option<String>> {
    match value {
        None | Some(Value::Nil) => Ok(None),
        Some(other) => live_player_arg(ctx, Some(other), method).map(Some),
    }
}

fn validate_optional_purchase_tail(
    values: &[Value],
    method: &str,
) -> mlua::Result<()> {
    if let Some(equip_val) = values.get(2) {
        if !matches!(equip_val, Value::Nil | Value::Boolean(_)) {
            return Err(mlua::Error::RuntimeError(format!(
                "{method} equipIfPurchased must be a boolean or nil"
            )));
        }
    }
    if let Some(currency_val) = values.get(3) {
        match currency_val {
            Value::Nil => {}
            Value::UserData(ud) if super::enums::enum_item_matches(ud, "CurrencyType")? => {}
            _ => {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} currencyType must be an Enum.CurrencyType item or nil"
                )))
            }
        }
    }
    Ok(())
}

fn player_user_id(ctx: &WorldRef, player_id: &str) -> i64 {
    world::get_property(ctx, player_id, "UserId")
        .ok()
        .and_then(|v| {
            v.as_i64().or_else(|| {
                v.as_f64()
                    .filter(|n| n.is_finite() && n.fract() == 0.0)
                    .map(|n| n as i64)
            })
        })
        .unwrap_or(0)
}

fn bool_attribute_override(
    ctx: &WorldRef,
    service_id: &str,
    specific_key: &str,
    wildcard_key: &str,
) -> Option<bool> {
    let world = ctx.borrow();
    if let Some(Json::Bool(flag)) = world.nodes.attribute(service_id, specific_key) {
        return Some(flag);
    }
    if let Some(Json::Bool(flag)) = world.nodes.attribute(service_id, wildcard_key) {
        return Some(flag);
    }
    None
}

fn marketplace_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !service_is_live(ctx, id, "MarketplaceService") {
        return Err(expected("MarketplaceService", method));
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "UserOwnsGamePassAsync" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(
                    "UserOwnsGamePassAsync expects (userId, gamePassId)".into(),
                ));
            }
            let user_id = service_i64_arg(values.first(), method, "userId")?;
            let pass_id = nonnegative_i64_arg(values.get(1), method, "gamePassId")?;
            let state_override = with_marketplace_service_state(lua, ctx, |state| {
                state
                    .user_gamepasses
                    .get(&(user_id, pass_id))
                    .copied()
                    .or_else(|| state.wildcard_gamepasses.get(&pass_id).copied())
            });
            let owned = state_override
                .or_else(|| {
                    bool_attribute_override(
                        ctx,
                        id,
                        &format!("GamePass_{user_id}_{pass_id}"),
                        &format!("GamePass_{pass_id}"),
                    )
                })
                .unwrap_or(false);
            out.push_back(Value::Boolean(owned));
        }
        "PlayerOwnsAsset" | "PlayerOwnsAssetAsync" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects (player, assetId)"
                )));
            }
            let player_id = live_player_arg(ctx, values.first(), method)?;
            let asset_id = nonnegative_i64_arg(values.get(1), method, "assetId")?;
            let uid = player_user_id(ctx, &player_id);
            let owned = bool_attribute_override(
                ctx,
                id,
                &format!("Asset_{uid}_{asset_id}"),
                &format!("Asset_{asset_id}"),
            )
            .unwrap_or(false);
            out.push_back(Value::Boolean(owned));
        }
        "PlayerOwnsBundle" | "PlayerOwnsBundleAsync" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects (player, bundleId)"
                )));
            }
            let player_id = live_player_arg(ctx, values.first(), method)?;
            let bundle_id = nonnegative_i64_arg(values.get(1), method, "bundleId")?;
            let uid = player_user_id(ctx, &player_id);
            let owned = bool_attribute_override(
                ctx,
                id,
                &format!("Bundle_{uid}_{bundle_id}"),
                &format!("Bundle_{bundle_id}"),
            )
            .unwrap_or(false);
            out.push_back(Value::Boolean(owned));
        }
        "GetProductInfo" | "GetProductInfoAsync" => {
            if values.is_empty() || values.len() > 2 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects (assetId, infoType?)"
                )));
            }
            let asset_id = nonnegative_i64_arg(values.first(), method, "assetId")?;
            if let Some(info_type_val) = values.get(1) {
                match info_type_val {
                    Value::Nil => {}
                    Value::UserData(ud) => {
                        ensure_enums(lua)?;
                        if !super::enums::enum_item_matches(ud, "InfoType")? {
                            return Err(mlua::Error::RuntimeError(format!(
                                "{method} infoType must be an Enum.InfoType item"
                            )));
                        }
                    }
                    _ => {
                        return Err(mlua::Error::RuntimeError(format!(
                            "{method} infoType must be an Enum.InfoType item"
                        )))
                    }
                }
            }
            let creator = lua.create_table_with_capacity(0, 4)?;
            creator.raw_set("Id", 1i64)?;
            creator.raw_set("Name", "Roblox")?;
            creator.raw_set("CreatorType", "User")?;
            creator.raw_set("HasVerifiedBadge", true)?;

            let info = lua.create_table_with_capacity(0, 12)?;
            info.raw_set("AssetId", asset_id)?;
            info.raw_set("ProductId", asset_id)?;
            info.raw_set("Name", format!("Asset_{asset_id}"))?;
            info.raw_set("Description", "")?;
            info.raw_set("AssetTypeId", 0i64)?;
            info.raw_set("IsForSale", false)?;
            info.raw_set("IsPublicDomain", false)?;
            info.raw_set("IsLimited", false)?;
            info.raw_set("IsLimitedUnique", false)?;
            info.raw_set("PriceInRobux", 0i64)?;
            info.raw_set("IconImageAssetId", 0i64)?;
            info.raw_set("Creator", creator)?;
            out.push_back(Value::Table(info));
        }
        "GetDeveloperProductsAsync" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetDeveloperProductsAsync takes no arguments".into(),
                ));
            }
            out.push_back(Value::UserData(lua.create_userdata(LocalPages {
                class_name: "StandardPages",
            })?));
        }
        "PromptPurchase" => {
            if values.len() < 2 || values.len() > 4 {
                return Err(mlua::Error::RuntimeError(
                    "PromptPurchase expects (player, assetId, equipIfPurchased?, currencyType?)"
                        .into(),
                ));
            }
            ensure_enums(lua)?;
            let player_id = live_player_arg(ctx, values.first(), method)?;
            let asset_id = nonnegative_i64_arg(values.get(1), method, "assetId")?;
            validate_optional_purchase_tail(&values, method)?;
            let player_inst = world::instance(lua, ctx, &player_id)?;
            fire_service_signal(
                lua,
                ctx,
                id,
                "PromptPurchaseFinished",
                MultiValue::from_vec(vec![
                    player_inst,
                    Value::Integer(asset_id),
                    Value::Boolean(false),
                ]),
            )?;
        }
        "PromptGamePassPurchase" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(
                    "PromptGamePassPurchase expects (player, gamePassId)".into(),
                ));
            }
            let player_id = live_player_arg(ctx, values.first(), method)?;
            let pass_id = nonnegative_i64_arg(values.get(1), method, "gamePassId")?;
            let player_inst = world::instance(lua, ctx, &player_id)?;
            fire_service_signal(
                lua,
                ctx,
                id,
                "PromptGamePassPurchaseFinished",
                MultiValue::from_vec(vec![
                    player_inst,
                    Value::Integer(pass_id),
                    Value::Boolean(false),
                ]),
            )?;
        }
        "PromptProductPurchase" => {
            if values.len() < 2 || values.len() > 4 {
                return Err(mlua::Error::RuntimeError(
                    "PromptProductPurchase expects (player, productId, equipIfPurchased?, currencyType?)"
                        .into(),
                ));
            }
            ensure_enums(lua)?;
            let player_id = live_player_arg(ctx, values.first(), method)?;
            let product_id = nonnegative_i64_arg(values.get(1), method, "productId")?;
            validate_optional_purchase_tail(&values, method)?;
            let uid = player_user_id(ctx, &player_id);
            fire_service_signal(
                lua,
                ctx,
                id,
                "PromptProductPurchaseFinished",
                MultiValue::from_vec(vec![
                    Value::Integer(uid),
                    Value::Integer(product_id),
                    Value::Boolean(false),
                ]),
            )?;
        }
        "PromptBundlePurchase" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(
                    "PromptBundlePurchase expects (player, bundleId)".into(),
                ));
            }
            let player_id = live_player_arg(ctx, values.first(), method)?;
            let bundle_id = nonnegative_i64_arg(values.get(1), method, "bundleId")?;
            let player_inst = world::instance(lua, ctx, &player_id)?;
            fire_service_signal(
                lua,
                ctx,
                id,
                "PromptBundlePurchaseFinished",
                MultiValue::from_vec(vec![
                    player_inst,
                    Value::Integer(bundle_id),
                    Value::Boolean(false),
                ]),
            )?;
        }
        "PromptPremiumPurchase" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "PromptPremiumPurchase expects one Player".into(),
                ));
            }
            let _player_id = live_player_arg(ctx, values.first(), method)?;
            fire_service_signal(
                lua,
                ctx,
                id,
                "PromptPremiumPurchaseFinished",
                MultiValue::new(),
            )?;
        }
        _ => return Err(expected("MarketplaceService", method)),
    }
    Ok(out)
}

fn marketplace_service_signal_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    if !service_is_live(ctx, id, "MarketplaceService") {
        return Ok(None);
    }
    match key {
        "PromptPurchaseFinished"
        | "PromptGamePassPurchaseFinished"
        | "PromptProductPurchaseFinished"
        | "PromptBundlePurchaseFinished"
        | "PromptPremiumPurchaseFinished" => super::signals::signal(lua, ctx, id, key).map(Some),
        _ => Ok(None),
    }
}

fn marketplace_service_readonly_setter(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    _value: Value,
) -> mlua::Result<bool> {
    if ctx.borrow().nodes.class_name(id) == Some("MarketplaceService") {
        return Err(mlua::Error::RuntimeError(format!(
            "property '{key}' is read-only"
        )));
    }
    Ok(false)
}

fn badge_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !service_is_live(ctx, id, "BadgeService") {
        return Err(expected("BadgeService", method));
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "UserHasBadgeAsync" | "UserHasBadge" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects (userId, badgeId)"
                )));
            }
            let user_id = service_i64_arg(values.first(), method, "userId")?;
            let badge_id = nonnegative_i64_arg(values.get(1), method, "badgeId")?;
            let has_badge = bool_attribute_override(
                ctx,
                id,
                &format!("Badge_{user_id}_{badge_id}"),
                &format!("Badge_{badge_id}"),
            )
            .unwrap_or(false);
            out.push_back(Value::Boolean(has_badge));
        }
        "GetBadgeInfoAsync" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "GetBadgeInfoAsync expects one badgeId".into(),
                ));
            }
            let badge_id = nonnegative_i64_arg(values.first(), method, "badgeId")?;
            let info = lua.create_table_with_capacity(0, 4)?;
            info.raw_set("Name", format!("Badge_{badge_id}"))?;
            info.raw_set("Description", "")?;
            info.raw_set("IconImageId", 0i64)?;
            info.raw_set("IsEnabled", true)?;
            out.push_back(Value::Table(info));
        }
        _ => return Err(expected("BadgeService", method)),
    }
    Ok(out)
}

fn group_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !service_is_live(ctx, id, "GroupService") {
        return Err(expected("GroupService", method));
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "GetGroupsAsync" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "GetGroupsAsync expects one userId".into(),
                ));
            }
            let _user_id = service_i64_arg(values.first(), method, "userId")?;
            out.push_back(Value::Table(lua.create_table()?));
        }
        "GetGroupInfoAsync" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "GetGroupInfoAsync expects one groupId".into(),
                ));
            }
            let group_id = nonnegative_i64_arg(values.first(), method, "groupId")?;
            let owner = lua.create_table_with_capacity(0, 2)?;
            owner.raw_set("Id", 1i64)?;
            owner.raw_set("Name", "Owner")?;

            let info = lua.create_table_with_capacity(0, 6)?;
            info.raw_set("Id", group_id)?;
            info.raw_set("Name", format!("Group_{group_id}"))?;
            info.raw_set("Owner", owner)?;
            info.raw_set("EmblemUrl", "")?;
            info.raw_set("Description", "")?;
            info.raw_set("Roles", lua.create_table()?)?;
            out.push_back(Value::Table(info));
        }
        _ => return Err(expected("GroupService", method)),
    }
    Ok(out)
}

fn parse_time_of_day(raw: &str) -> mlua::Result<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err(mlua::Error::RuntimeError(
            "Lighting.TimeOfDay expects 'HH:MM:SS' or 'HH:MM'".into(),
        ));
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if !matches!(parts.len(), 2 | 3) {
        return Err(mlua::Error::RuntimeError(
            "Lighting.TimeOfDay expects 'HH:MM:SS' or 'HH:MM'".into(),
        ));
    }
    let parse_part = |part: &str| -> mlua::Result<u32> {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(mlua::Error::RuntimeError(
                "Lighting.TimeOfDay expects non-negative integer fields".into(),
            ));
        }
        part.parse::<u32>().map_err(|_| {
            mlua::Error::RuntimeError("Lighting.TimeOfDay component overflow".into())
        })
    };
    let hh = parse_part(parts[0])?;
    let mm = parse_part(parts[1])?;
    let ss = if parts.len() == 3 {
        parse_part(parts[2])?
    } else {
        0
    };
    if mm >= 60 || ss >= 60 || hh > 24 || (hh == 24 && (mm != 0 || ss != 0)) {
        return Err(mlua::Error::RuntimeError(
            "Lighting.TimeOfDay is out of 24-hour range".into(),
        ));
    }
    let total_secs = ((hh % 24) * 3600 + mm * 60 + ss) as f64;
    Ok(total_secs / 60.0)
}

fn format_time_of_day(minutes: f64) -> String {
    let wrapped_minutes = minutes.rem_euclid(1440.0);
    let total_secs = ((wrapped_minutes * 60.0).round() as i64).rem_euclid(86_400);
    let hh = total_secs / 3600;
    let mm = (total_secs % 3600) / 60;
    let ss = total_secs % 60;
    format!("{hh:02}:{mm:02}:{ss:02}")
}

fn lighting_effective_minutes(ctx: &WorldRef, id: &str) -> f64 {
    if let Ok(val) = world::get_property(ctx, id, "ClockTime") {
        if let Some(hours) = val.as_f64().filter(|n| n.is_finite()) {
            return hours.rem_euclid(24.0) * 60.0;
        }
    }
    if let Ok(Json::String(tod)) = world::get_property(ctx, id, "TimeOfDay") {
        if let Ok(mins) = parse_time_of_day(&tod) {
            return mins;
        }
    }
    DEFAULT_LIGHTING_MINUTES
}

fn lighting_effective_latitude(ctx: &WorldRef, id: &str) -> f64 {
    if let Ok(val) = world::get_property(ctx, id, "GeographicLatitude") {
        if let Some(lat) = val.as_f64().filter(|n| n.is_finite()) {
            return lat;
        }
    }
    DEFAULT_GEOGRAPHIC_LATITUDE
}

fn lighting_sun_unit_vector(clock_time: f64, geographic_latitude: f64) -> [f32; 3] {
    let solar_angle = ((clock_time.rem_euclid(24.0) - 12.0) / 12.0) * std::f64::consts::PI;
    let lat_rad = geographic_latitude.to_radians();
    let x = -solar_angle.sin();
    let y_eq = solar_angle.cos();
    let y = y_eq * lat_rad.cos();
    let z = -y_eq * lat_rad.sin();
    let norm = (x * x + y * y + z * z).sqrt();
    if norm > 1e-12 && norm.is_finite() {
        [(x / norm) as f32, (y / norm) as f32, (z / norm) as f32]
    } else {
        [0.0, 1.0, 0.0]
    }
}

fn sync_lighting_minutes(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    raw_minutes: f64,
) -> mlua::Result<()> {
    let wrapped_minutes = raw_minutes.rem_euclid(1440.0);
    let next_clock = wrapped_minutes / 60.0;
    let next_tod = format_time_of_day(wrapped_minutes);

    let prev_minutes = lighting_effective_minutes(ctx, id);
    let prev_clock = prev_minutes / 60.0;
    let prev_tod = world::get_property(ctx, id, "TimeOfDay")
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format_time_of_day(prev_minutes));

    world::set_engine_property(ctx, id, "ClockTime", json!(next_clock), None)?;
    world::set_engine_property(ctx, id, "TimeOfDay", json!(next_tod), None)?;

    let clock_changed = (prev_clock - next_clock).abs() > 1e-12;
    let tod_changed = prev_tod != next_tod;
    if lua.app_data_ref::<super::signals::SignalHubRef>().is_some() {
        if clock_changed {
            world::emit_property_changed_direct(lua, ctx, id, "ClockTime")?;
        }
        if tod_changed {
            world::emit_property_changed_direct(lua, ctx, id, "TimeOfDay")?;
        }
        if clock_changed || tod_changed {
            fire_service_signal(
                lua,
                ctx,
                id,
                "LightingChanged",
                MultiValue::from_vec(vec![Value::Boolean(false)]),
            )?;
        }
    }
    Ok(())
}

fn lighting_property_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    if !service_is_live(ctx, id, "Lighting") {
        return Ok(None);
    }
    match key {
        "ClockTime" => {
            let mins = lighting_effective_minutes(ctx, id);
            Ok(Some(Value::Number(mins / 60.0)))
        }
        "TimeOfDay" => {
            let mins = lighting_effective_minutes(ctx, id);
            let formatted = format_time_of_day(mins);
            Ok(Some(Value::String(lua.create_string(&formatted)?)))
        }
        "GeographicLatitude" => Ok(Some(Value::Number(lighting_effective_latitude(ctx, id)))),
        "LightingChanged" => super::signals::signal(lua, ctx, id, "LightingChanged").map(Some),
        _ => Ok(None),
    }
}

fn lighting_property_setter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    value: Value,
) -> mlua::Result<bool> {
    if !service_is_live(ctx, id, "Lighting") {
        return Ok(false);
    }
    match key {
        "ClockTime" => {
            let hours = match value {
                Value::Integer(n) => n as f64,
                Value::Number(n) if n.is_finite() => n,
                _ => {
                    return Err(mlua::Error::RuntimeError(
                        "Lighting.ClockTime must be a finite number".into(),
                    ))
                }
            };
            sync_lighting_minutes(lua, ctx, id, hours.rem_euclid(24.0) * 60.0)?;
            Ok(true)
        }
        "TimeOfDay" => {
            let Value::String(raw) = value else {
                return Err(mlua::Error::RuntimeError(
                    "Lighting.TimeOfDay must be a string".into(),
                ));
            };
            let mins = parse_time_of_day(&raw.to_str()?)?;
            sync_lighting_minutes(lua, ctx, id, mins)?;
            Ok(true)
        }
        "GeographicLatitude" => {
            let lat = match value {
                Value::Integer(n) => n as f64,
                Value::Number(n) if n.is_finite() => n,
                _ => {
                    return Err(mlua::Error::RuntimeError(
                        "Lighting.GeographicLatitude must be a finite number".into(),
                    ))
                }
            };
            let prev = lighting_effective_latitude(ctx, id);
            world::set_engine_property(ctx, id, "GeographicLatitude", json!(lat), None)?;
            if (prev - lat).abs() > 1e-12
                && lua.app_data_ref::<super::signals::SignalHubRef>().is_some()
            {
                world::emit_property_changed_direct(lua, ctx, id, "GeographicLatitude")?;
                fire_service_signal(
                    lua,
                    ctx,
                    id,
                    "LightingChanged",
                    MultiValue::from_vec(vec![Value::Boolean(false)]),
                )?;
            }
            Ok(true)
        }
        "LightingChanged" => Err(mlua::Error::RuntimeError(
            "property 'LightingChanged' is read-only".into(),
        )),
        _ => Ok(false),
    }
}

fn lighting_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !service_is_live(ctx, id, "Lighting") {
        return Err(expected("Lighting", method));
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "GetMinutesAfterMidnight" | "getMinutesAfterMidnight" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} takes no arguments"
                )));
            }
            out.push_back(Value::Number(lighting_effective_minutes(ctx, id)));
        }
        "SetMinutesAfterMidnight" | "setMinutesAfterMidnight" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects one finite number"
                )));
            }
            let minutes = match values[0] {
                Value::Integer(n) => n as f64,
                Value::Number(n) if n.is_finite() => n,
                _ => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "{method} expects a finite number"
                    )))
                }
            };
            sync_lighting_minutes(lua, ctx, id, minutes)?;
        }
        "GetSunDirection" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetSunDirection takes no arguments".into(),
                ));
            }
            let clock = lighting_effective_minutes(ctx, id) / 60.0;
            let lat = lighting_effective_latitude(ctx, id);
            let [x, y, z] = lighting_sun_unit_vector(clock, lat);
            out.push_back(Value::Vector(Vector::new(x, y, z)));
        }
        "GetMoonDirection" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetMoonDirection takes no arguments".into(),
                ));
            }
            let clock = lighting_effective_minutes(ctx, id) / 60.0;
            let lat = lighting_effective_latitude(ctx, id);
            let [x, y, z] = lighting_sun_unit_vector(clock, lat);
            out.push_back(Value::Vector(Vector::new(-x, -y, -z)));
        }
        "GetMoonPhase" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetMoonPhase takes no arguments".into(),
                ));
            }
            let phase = ctx
                .borrow()
                .nodes
                .attribute(id, "MoonPhase")
                .and_then(|v| v.as_f64())
                .filter(|p| p.is_finite() && (0.0..=1.0).contains(p))
                .unwrap_or(DEFAULT_MOON_PHASE);
            out.push_back(Value::Number(phase));
        }
        _ => return Err(expected("Lighting", method)),
    }
    Ok(out)
}

fn chat_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !service_is_live(ctx, id, "Chat") {
        return Err(expected("Chat", method));
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "FilterStringAsync" => {
            if values.len() != 3 {
                return Err(mlua::Error::RuntimeError(
                    "FilterStringAsync expects (stringToFilter, playerFrom, playerTo)".into(),
                ));
            }
            let Value::String(ref raw) = values[0] else {
                return Err(mlua::Error::RuntimeError(
                    "FilterStringAsync expects a string".into(),
                ));
            };
            if raw.as_bytes().len() > MAX_URL_BYTES {
                return Err(mlua::Error::RuntimeError(
                    "FilterStringAsync input exceeds 1 MiB".into(),
                ));
            }
            let _ = optional_live_player_arg(ctx, values.get(1), method)?;
            let _ = optional_live_player_arg(ctx, values.get(2), method)?;
            out.push_back(Value::String(raw.clone()));
        }
        "FilterStringForBroadcast" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(
                    "FilterStringForBroadcast expects (stringToFilter, playerFrom)".into(),
                ));
            }
            let Value::String(ref raw) = values[0] else {
                return Err(mlua::Error::RuntimeError(
                    "FilterStringForBroadcast expects a string".into(),
                ));
            };
            if raw.as_bytes().len() > MAX_URL_BYTES {
                return Err(mlua::Error::RuntimeError(
                    "FilterStringForBroadcast input exceeds 1 MiB".into(),
                ));
            }
            let _ = optional_live_player_arg(ctx, values.get(1), method)?;
            out.push_back(Value::String(raw.clone()));
        }
        "CanUserChatAsync" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "CanUserChatAsync expects one userId".into(),
                ));
            }
            let _uid = service_i64_arg(values.first(), method, "userId")?;
            out.push_back(Value::Boolean(true));
        }
        "CanUsersChatAsync" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(
                    "CanUsersChatAsync expects (userIdFrom, userIdTo)".into(),
                ));
            }
            let _u1 = service_i64_arg(values.first(), method, "userIdFrom")?;
            let _u2 = service_i64_arg(values.get(1), method, "userIdTo")?;
            out.push_back(Value::Boolean(true));
        }
        "Chat" | "ChatLocal" => {
            if !(2..=3).contains(&values.len()) {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects (partOrCharacter, message, color?)"
                )));
            }
            let Some(target_id) = world::instance_id(&values[0]) else {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects a BasePart or Model Instance"
                )));
            };
            if !world::instance_belongs_to(&values[0], ctx)
                || !ctx.borrow().nodes.contains_key(&target_id)
            {
                return Err(mlua::Error::RuntimeError(
                    "partOrCharacter belongs to a different world".into(),
                ));
            }
            if !ctx.borrow().nodes.is_live(&target_id)
                || (!world::is_a(ctx, &target_id, "BasePart")
                    && !world::is_a(ctx, &target_id, "Model"))
            {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects a live BasePart or Model Instance"
                )));
            }
            let Value::String(ref raw_msg) = values[1] else {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} expects a string message"
                )));
            };
            let msg_bytes = raw_msg.as_bytes();
            if msg_bytes.len() > MAX_NOTIFICATION_TEXT_BYTES || msg_bytes.contains(&0) {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} message must be UTF-8 up to {MAX_NOTIFICATION_TEXT_BYTES} bytes without NUL"
                )));
            }
            let _ = raw_msg.to_str()?;
            ensure_enums(lua)?;
            let color_item = match values.get(2) {
                None | Some(Value::Nil) => super::enums::enum_item(lua, "ChatColor", "White")?,
                Some(Value::UserData(ud)) if super::enums::enum_item_matches(ud, "ChatColor")? => {
                    ud.clone()
                }
                Some(Value::String(s)) => {
                    let color_name = s.to_str()?;
                    match color_name.as_ref() {
                        "Blue" | "Green" | "Red" | "White" => {
                            super::enums::enum_item(lua, "ChatColor", &color_name)?
                        }
                        _ => {
                            return Err(mlua::Error::RuntimeError(format!(
                                "{method} color must be an Enum.ChatColor item"
                            )))
                        }
                    }
                }
                _ => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "{method} color must be an Enum.ChatColor item"
                    )))
                }
            };
            let target_inst = world::instance(lua, ctx, &target_id)?;
            fire_service_signal(
                lua,
                ctx,
                id,
                "Chatted",
                MultiValue::from_vec(vec![
                    target_inst,
                    Value::String(raw_msg.clone()),
                    Value::UserData(color_item),
                ]),
            )?;
        }
        _ => return Err(expected("Chat", method)),
    }
    Ok(out)
}

fn chat_signal_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    if key != "Chatted" || !service_is_live(ctx, id, "Chat") {
        return Ok(None);
    }
    super::signals::signal(lua, ctx, id, "Chatted").map(Some)
}

fn chat_readonly_setter(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    _value: Value,
) -> mlua::Result<bool> {
    if key == "Chatted" && ctx.borrow().nodes.class_name(id) == Some("Chat") {
        return Err(mlua::Error::RuntimeError(
            "property 'Chatted' is read-only".into(),
        ));
    }
    Ok(false)
}

fn social_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !service_is_live(ctx, id, "SocialService") {
        return Err(expected("SocialService", method));
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "CanSendGameInviteAsync" => {
            if values.is_empty() || values.len() > 2 {
                return Err(mlua::Error::RuntimeError(
                    "CanSendGameInviteAsync expects (player, recipientId?)".into(),
                ));
            }
            let _player_id = live_player_arg(ctx, values.first(), method)?;
            if let Some(recipient_val) = values.get(1) {
                if !matches!(recipient_val, Value::Nil) {
                    let _ = service_i64_arg(Some(recipient_val), method, "recipientId")?;
                }
            }
            out.push_back(Value::Boolean(false));
        }
        "PromptGameInvite" => {
            if values.is_empty() || values.len() > 2 {
                return Err(mlua::Error::RuntimeError(
                    "PromptGameInvite expects (player, experienceInviteOptions?)".into(),
                ));
            }
            let player_id = live_player_arg(ctx, values.first(), method)?;
            if let Some(opts_val) = values.get(1) {
                match opts_val {
                    Value::Nil => {}
                    other => {
                        let Some(opts_id) = world::instance_id(other) else {
                            return Err(mlua::Error::RuntimeError(
                                "PromptGameInvite expects an ExperienceInviteOptions Instance or nil"
                                    .into(),
                            ));
                        };
                        if !world::instance_belongs_to(other, ctx)
                            || !ctx.borrow().nodes.contains_key(&opts_id)
                        {
                            return Err(mlua::Error::RuntimeError(
                                "ExperienceInviteOptions belongs to a different world".into(),
                            ));
                        }
                        if !world::is_a(ctx, &opts_id, "ExperienceInviteOptions")
                            || !ctx.borrow().nodes.is_live(&opts_id)
                        {
                            return Err(mlua::Error::RuntimeError(
                                "PromptGameInvite expects a live ExperienceInviteOptions Instance"
                                    .into(),
                            ));
                        }
                    }
                }
            }
            let player_inst = world::instance(lua, ctx, &player_id)?;
            let recipients = lua.create_table()?;
            fire_service_signal(
                lua,
                ctx,
                id,
                "GameInvitePromptClosed",
                MultiValue::from_vec(vec![player_inst, Value::Table(recipients)]),
            )?;
        }
        _ => return Err(expected("SocialService", method)),
    }
    Ok(out)
}

fn social_service_signal_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> mlua::Result<Option<Value>> {
    if key != "GameInvitePromptClosed" || !service_is_live(ctx, id, "SocialService") {
        return Ok(None);
    }
    super::signals::signal(lua, ctx, id, "GameInvitePromptClosed").map(Some)
}

fn social_service_readonly_setter(
    _lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    _value: Value,
) -> mlua::Result<bool> {
    if key == "GameInvitePromptClosed" && ctx.borrow().nodes.class_name(id) == Some("SocialService")
    {
        return Err(mlua::Error::RuntimeError(
            "property 'GameInvitePromptClosed' is read-only".into(),
        ));
    }
    Ok(false)
}

fn avatar_editor_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !service_is_live(ctx, id, "AvatarEditorService") {
        return Err(expected("AvatarEditorService", method));
    }
    let values = collect_args(args);
    match method {
        "SearchCatalog" | "SearchCatalogAsync" => {
            if values.len() > 1 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{method} accepts at most one CatalogSearchParams argument"
                )));
            }
            if let Some(param) = values.first() {
                let valid = match param {
                    Value::Nil | Value::Table(_) => true,
                    Value::UserData(ud) => ud.get::<Value>("SearchKeyword").is_ok(),
                    _ => false,
                };
                if !valid {
                    return Err(mlua::Error::RuntimeError(format!(
                        "{method} expects a CatalogSearchParams, table, or nil"
                    )));
                }
            }
            Ok(MultiValue::from_vec(vec![Value::UserData(
                lua.create_userdata(LocalPages {
                    class_name: "CatalogPages",
                })?,
            )]))
        }
        _ => Err(expected("AvatarEditorService", method)),
    }
}

fn parse_legacy_collision_groups(raw: &str) -> Option<Vec<PhysicsCollisionGroupRow>> {
    if raw.is_empty() {
        return Some(vec![PhysicsCollisionGroupRow {
            id: 0,
            mask: u32::MAX,
            name: "Default".into(),
        }]);
    }
    let mut rows = Vec::new();
    let mut seen_ids = 0u32;
    let mut seen_names = HashSet::new();
    for entry in raw.split('\\') {
        let mut parts = entry.split('^');
        let name = parts.next()?;
        let id = parts.next()?.parse::<u8>().ok()?;
        let mask = parts.next()?.parse::<i64>().ok()?;
        if parts.next().is_some()
            || id >= 32
            || mask < (i32::MIN as i64)
            || mask > (u32::MAX as i64)
            || (seen_ids & (1u32 << id)) != 0
            || !seen_names.insert(name.to_owned())
            || (id == 0) != (name == "Default")
        {
            return None;
        }
        seen_ids |= 1u32 << id;
        rows.push(PhysicsCollisionGroupRow {
            id,
            mask: mask as u32,
            name: name.to_owned(),
        });
    }
    if (seen_ids & 1) == 0 {
        return None;
    }
    rows.sort_by_key(|r| r.id);
    Some(rows)
}

fn parse_binary_collision_group_data(bytes: &[u8]) -> Option<Vec<PhysicsCollisionGroupRow>> {
    fn next_u8(bytes: &[u8], pos: &mut usize) -> Option<u8> {
        let b = *bytes.get(*pos)?;
        *pos += 1;
        Some(b)
    }
    if bytes.is_empty() {
        return Some(vec![PhysicsCollisionGroupRow {
            id: 0,
            mask: u32::MAX,
            name: "Default".into(),
        }]);
    }
    let mut p = 0usize;
    if next_u8(bytes, &mut p)? != 1 {
        return None;
    }
    let count = next_u8(bytes, &mut p)? as usize;
    if count == 0 || count > MAX_COLLISION_GROUPS {
        return None;
    }
    let mut rows = Vec::with_capacity(count);
    let mut seen_ids = 0u32;
    let mut seen_names = HashSet::with_capacity(count);
    for _ in 0..count {
        let id = next_u8(bytes, &mut p)?;
        if next_u8(bytes, &mut p)? != 4 {
            return None;
        }
        let mut mask = 0u32;
        for shift in (0..32).step_by(8) {
            mask |= (next_u8(bytes, &mut p)? as u32) << shift;
        }
        let len = next_u8(bytes, &mut p)? as usize;
        let end = p.checked_add(len)?;
        let name = std::str::from_utf8(bytes.get(p..end)?).ok()?.to_owned();
        p = end;
        if id >= 32
            || (seen_ids & (1u32 << id)) != 0
            || !seen_names.insert(name.clone())
            || (id == 0) != (name == "Default")
        {
            return None;
        }
        seen_ids |= 1u32 << id;
        rows.push(PhysicsCollisionGroupRow { id, mask, name });
    }
    if p != bytes.len() || (seen_ids & 1) == 0 {
        return None;
    }
    rows.sort_by_key(|r| r.id);
    Some(rows)
}

fn load_workspace_collision_groups(ctx: &WorldRef) -> Option<Vec<PhysicsCollisionGroupRow>> {
    let world = ctx.borrow();
    let ws_id = world
        .services
        .get("Workspace")
        .cloned()
        .or_else(|| world.nodes.first_live_id_of_class("Workspace"))?;
    if let Ok(raw_data) = world::get_property_from_world(&world, &ws_id, "CollisionGroupData") {
        if let Some(s) = raw_data.as_str() {
            if s.len() <= 4096 {
                return parse_binary_collision_group_data(s.as_bytes());
            }
        } else if let Some(hex) = raw_data.get("$bytes_hex").and_then(Json::as_str) {
            if hex.len() % 2 == 0 && hex.len() <= 8192 {
                let decoded: Option<Vec<u8>> = hex
                    .as_bytes()
                    .chunks_exact(2)
                    .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
                    .collect();
                if let Some(bytes) = decoded {
                    return parse_binary_collision_group_data(&bytes);
                }
            }
        }
    }
    if let Ok(Json::String(legacy)) =
        world::get_property_from_world(&world, &ws_id, "CollisionGroups")
    {
        return parse_legacy_collision_groups(&legacy);
    }
    None
}

/// Workspace's collision groups in the binary form a place file stores
/// (`CollisionGroupData`): version 1, a count, then per group its id, mask width 4, the
/// mask (little-endian) and its length-prefixed name. Only Default when none are known.
pub(super) fn collision_group_data(ctx: &WorldRef) -> Vec<u8> {
    let rows = load_workspace_collision_groups(ctx).unwrap_or_else(|| {
        vec![PhysicsCollisionGroupRow { id: 0, mask: u32::MAX, name: "Default".into() }]
    });
    let mut out = vec![1, rows.len() as u8];
    for row in rows {
        out.extend_from_slice(&[row.id, 4]);
        out.extend_from_slice(&row.mask.to_le_bytes());
        out.push(row.name.len() as u8);
        out.extend_from_slice(row.name.as_bytes());
    }
    out
}

fn sync_workspace_collision_groups(ctx: &WorldRef, rows: &[PhysicsCollisionGroupRow]) {
    let ws_info = {
        let world = ctx.borrow();
        let ws_id = world
            .services
            .get("Workspace")
            .cloned()
            .or_else(|| world.nodes.first_live_id_of_class("Workspace"));
        ws_id.map(|wid| {
            let has_binary =
                world::get_property_from_world(&world, &wid, "CollisionGroupData").is_ok();
            (wid, has_binary)
        })
    };
    let Some((ws_id, false)) = ws_info else {
        return;
    };
    let serialized = rows
        .iter()
        .map(|row| format!("{}^{}^{}", row.name, row.id, row.mask as i32))
        .collect::<Vec<_>>()
        .join("\\");
    let _ = world::set_engine_property(ctx, &ws_id, "CollisionGroups", json!(serialized), None);
}

fn validate_collision_group_name(value: Option<&Value>, method: &str) -> mlua::Result<String> {
    let Some(Value::String(raw)) = value else {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} expects a collision group name string"
        )));
    };
    let bytes = raw.as_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_COLLISION_GROUP_NAME_BYTES
        || bytes.contains(&0)
        || bytes.contains(&b'\\')
        || bytes.contains(&b'^')
    {
        return Err(mlua::Error::RuntimeError(format!(
            "{method} expects a valid non-empty collision group name up to {MAX_COLLISION_GROUP_NAME_BYTES} bytes"
        )));
    }
    Ok(raw.to_str()?.to_string())
}

fn ensure_physics_groups_initialized(lua: &Lua, ctx: &WorldRef) {
    let needs_init = with_physics_service_state(lua, ctx, |state| !state.initialized);
    if needs_init {
        let loaded = load_workspace_collision_groups(ctx);
        with_physics_service_state(lua, ctx, |state| {
            if !state.initialized {
                if let Some(rows) = loaded {
                    state.rows = rows;
                }
                state.initialized = true;
            }
        });
    }
}

fn physics_service_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !service_is_live(ctx, id, "PhysicsService") {
        return Err(expected("PhysicsService", method));
    }
    let values = collect_args(args);
    if method == "GetMaxCollisionGroups" {
        if !values.is_empty() {
            return Err(mlua::Error::RuntimeError(
                "GetMaxCollisionGroups takes no arguments".into(),
            ));
        }
        return Ok(MultiValue::from_vec(vec![Value::Integer(
            MAX_COLLISION_GROUPS as i64,
        )]));
    }
    ensure_physics_groups_initialized(lua, ctx);
    let mut out = MultiValue::new();
    match method {
        "RegisterCollisionGroup" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "RegisterCollisionGroup expects one group name".into(),
                ));
            }
            let name = validate_collision_group_name(values.first(), method)?;
            let snapshot_rows =
                with_physics_service_state(lua, ctx, |state| -> mlua::Result<_> {
                    if state.rows.iter().any(|r| r.name == name) {
                        return Err(mlua::Error::RuntimeError(format!(
                            "collision group '{name}' is already registered"
                        )));
                    }
                    if state.rows.len() >= MAX_COLLISION_GROUPS {
                        return Err(mlua::Error::RuntimeError(format!(
                            "PhysicsService collision group limit ({MAX_COLLISION_GROUPS}) exceeded"
                        )));
                    }
                    let mut used = 0u32;
                    for r in &state.rows {
                        used |= 1u32 << r.id;
                    }
                    let next_id = (1u8..32)
                        .find(|&candidate| (used & (1u32 << candidate)) == 0)
                        .ok_or_else(|| {
                            mlua::Error::RuntimeError("no free collision group ID".into())
                        })?;
                    for r in &mut state.rows {
                        r.mask |= 1u32 << next_id;
                    }
                    state.rows.push(PhysicsCollisionGroupRow {
                        id: next_id,
                        mask: u32::MAX,
                        name,
                    });
                    state.rows.sort_by_key(|r| r.id);
                    Ok(state.rows.clone())
                })?;
            sync_workspace_collision_groups(ctx, &snapshot_rows);
        }
        "UnregisterCollisionGroup" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "UnregisterCollisionGroup expects one group name".into(),
                ));
            }
            let name = validate_collision_group_name(values.first(), method)?;
            if name == "Default" {
                return Err(mlua::Error::RuntimeError(
                    "Default collision group cannot be unregistered".into(),
                ));
            }
            let snapshot_rows =
                with_physics_service_state(lua, ctx, |state| -> mlua::Result<_> {
                    let Some(pos) = state.rows.iter().position(|r| r.name == name) else {
                        return Err(mlua::Error::RuntimeError(format!(
                            "collision group '{name}' is not registered"
                        )));
                    };
                    let removed = state.rows.remove(pos);
                    for r in &mut state.rows {
                        r.mask |= 1u32 << removed.id;
                    }
                    Ok(state.rows.clone())
                })?;
            sync_workspace_collision_groups(ctx, &snapshot_rows);
        }
        "RenameCollisionGroup" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(
                    "RenameCollisionGroup expects (from, to)".into(),
                ));
            }
            let from = validate_collision_group_name(values.first(), method)?;
            let to = validate_collision_group_name(values.get(1), method)?;
            if from == "Default" || to == "Default" {
                return Err(mlua::Error::RuntimeError(
                    "Default collision group cannot be renamed".into(),
                ));
            }
            let snapshot_rows =
                with_physics_service_state(lua, ctx, |state| -> mlua::Result<_> {
                    if from != to && state.rows.iter().any(|r| r.name == to) {
                        return Err(mlua::Error::RuntimeError(format!(
                            "collision group '{to}' is already registered"
                        )));
                    }
                    let Some(row) = state.rows.iter_mut().find(|r| r.name == from) else {
                        return Err(mlua::Error::RuntimeError(format!(
                            "collision group '{from}' is not registered"
                        )));
                    };
                    row.name = to;
                    Ok(state.rows.clone())
                })?;
            sync_workspace_collision_groups(ctx, &snapshot_rows);
        }
        "IsCollisionGroupRegistered" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "IsCollisionGroupRegistered expects one group name".into(),
                ));
            }
            let name = validate_collision_group_name(values.first(), method)?;
            let registered = with_physics_service_state(lua, ctx, |state| {
                state.rows.iter().any(|r| r.name == name)
            });
            out.push_back(Value::Boolean(registered));
        }
        "GetRegisteredCollisionGroups" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetRegisteredCollisionGroups takes no arguments".into(),
                ));
            }
            let rows = with_physics_service_state(lua, ctx, |state| state.rows.clone());
            let arr = lua.create_table_with_capacity(rows.len(), 0)?;
            for (idx, row) in rows.iter().enumerate() {
                let entry = lua.create_table_with_capacity(0, 2)?;
                entry.raw_set("name", row.name.as_str())?;
                entry.raw_set("mask", (row.mask as i32) as i64)?;
                arr.raw_set(idx + 1, entry)?;
            }
            out.push_back(Value::Table(arr));
        }
        "CollisionGroupSetCollidable" => {
            if values.len() != 3 {
                return Err(mlua::Error::RuntimeError(
                    "CollisionGroupSetCollidable expects (name1, name2, collidable)".into(),
                ));
            }
            let name1 = validate_collision_group_name(values.first(), method)?;
            let name2 = validate_collision_group_name(values.get(1), method)?;
            let Value::Boolean(collidable) = values[2] else {
                return Err(mlua::Error::RuntimeError(
                    "CollisionGroupSetCollidable expects a boolean collidable flag".into(),
                ));
            };
            let snapshot_rows =
                with_physics_service_state(lua, ctx, |state| -> mlua::Result<_> {
                    let id1 = state
                        .rows
                        .iter()
                        .find(|r| r.name == name1)
                        .map(|r| r.id)
                        .ok_or_else(|| {
                            mlua::Error::RuntimeError(format!(
                                "collision group '{name1}' is not registered"
                            ))
                        })?;
                    let id2 = state
                        .rows
                        .iter()
                        .find(|r| r.name == name2)
                        .map(|r| r.id)
                        .ok_or_else(|| {
                            mlua::Error::RuntimeError(format!(
                                "collision group '{name2}' is not registered"
                            ))
                        })?;
                    for row in &mut state.rows {
                        if row.id == id1 {
                            if collidable {
                                row.mask |= 1u32 << id2;
                            } else {
                                row.mask &= !(1u32 << id2);
                            }
                        }
                        if row.id == id2 {
                            if collidable {
                                row.mask |= 1u32 << id1;
                            } else {
                                row.mask &= !(1u32 << id1);
                            }
                        }
                    }
                    Ok(state.rows.clone())
                })?;
            sync_workspace_collision_groups(ctx, &snapshot_rows);
        }
        "CollisionGroupsAreCollidable" => {
            if values.len() != 2 {
                return Err(mlua::Error::RuntimeError(
                    "CollisionGroupsAreCollidable expects (name1, name2)".into(),
                ));
            }
            let name1 = validate_collision_group_name(values.first(), method)?;
            let name2 = validate_collision_group_name(values.get(1), method)?;
            let collidable =
                with_physics_service_state(lua, ctx, |state| -> mlua::Result<bool> {
                    let row1 = state
                        .rows
                        .iter()
                        .find(|r| r.name == name1)
                        .ok_or_else(|| {
                            mlua::Error::RuntimeError(format!(
                                "collision group '{name1}' is not registered"
                            ))
                        })?;
                    let row2 = state
                        .rows
                        .iter()
                        .find(|r| r.name == name2)
                        .ok_or_else(|| {
                            mlua::Error::RuntimeError(format!(
                                "collision group '{name2}' is not registered"
                            ))
                        })?;
                    Ok((row1.mask & (1u32 << row2.id)) != 0
                        && (row2.mask & (1u32 << row1.id)) != 0)
                })?;
            out.push_back(Value::Boolean(collidable));
        }
        _ => return Err(expected("PhysicsService", method)),
    }
    Ok(out)
}

fn datamodel_method(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    method: &str,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    {
        let world = ctx.borrow();
        if world.nodes.class_name(id) != Some("DataModel")
            || world.nodes.parent(id) != Some(None)
            || !world.nodes.is_live(id)
        {
            return Err(expected("DataModel", method));
        }
    }
    let values = collect_args(args);
    let mut out = MultiValue::new();
    match method {
        "BindToClose" => {
            if values.len() != 1 {
                return Err(mlua::Error::RuntimeError(
                    "BindToClose expects one callback function".into(),
                ));
            }
            let Value::Function(ref func) = values[0] else {
                return Err(mlua::Error::RuntimeError(
                    "BindToClose expects a function".into(),
                ));
            };
            with_datamodel_runtime_state(lua, ctx, |state| -> mlua::Result<()> {
                if state.close_callbacks.len() >= MAX_CLOSE_CALLBACKS {
                    return Err(mlua::Error::RuntimeError(format!(
                        "DataModel:BindToClose callback limit ({MAX_CLOSE_CALLBACKS}) exceeded"
                    )));
                }
                state.close_callbacks.push(func.clone());
                Ok(())
            })?;
        }
        "GetJobsInfo" => {
            if !values.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "GetJobsInfo takes no arguments".into(),
                ));
            }
            let fps_fn = with_workspace_runtime_state(lua, ctx, |state| state.fps_getter.clone());
            let fps = fps_fn
                .and_then(|func| func.call::<f64>(()).ok())
                .filter(|&cap| cap.is_finite() && cap > 0.0)
                .unwrap_or(60.0);
            let jobs = [
                ("WaitingHybridScriptsJob", 0.01f64, fps, 0.0002f64),
                ("Heartbeat", 0.005f64, fps, 0.0001f64),
                ("Physics", 0.02f64, fps, 0.0004f64),
                ("Render", 0.01f64, fps, 0.0002f64),
            ];
            let list = lua.create_table_with_capacity(jobs.len(), 0)?;
            for (idx, (name, duty_cycle, steps_per_sec, step_time)) in jobs.into_iter().enumerate()
            {
                let row = lua.create_table_with_capacity(0, 4)?;
                row.raw_set("Name", name)?;
                row.raw_set("DutyCycle", duty_cycle)?;
                row.raw_set("StepsPerSecond", steps_per_sec)?;
                row.raw_set("StepTime", step_time)?;
                list.raw_set(idx + 1, row)?;
            }
            out.push_back(Value::Table(list));
        }
        _ => return Err(expected("DataModel", method)),
    }
    Ok(out)
}

fn register_method_if_absent(
    ctx: &WorldRef,
    class: &'static str,
    name: &'static str,
    method: world::Method,
) {
    if ctx.borrow().methods.get(&(class, name)).is_some() {
        return;
    }
    world::register_method(ctx, class, name, method);
}

fn local_player_id(ctx: &WorldRef) -> Option<String> {
    let world = ctx.borrow();
    let id = world.snapshot.get("local_player")?.as_str()?;
    if world.nodes.class_name(id) != Some("Player") || !world.nodes.is_live(id) {
        return None;
    }
    Some(id.to_owned())
}

fn player_local_player(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    _key: &str,
) -> mlua::Result<Option<Value>> {
    if ctx.borrow().nodes.class_name(id) != Some("Players") {
        return Ok(None);
    }
    match local_player_id(ctx) {
        Some(player) => Ok(Some(world::instance(lua, ctx, &player)?)),
        None => Ok(Some(Value::Nil)),
    }
}

pub fn install(lua: &Lua, ctx: &WorldRef) -> mlua::Result<()> {
    ensure_enums(lua)?;
    ensure_value_types(lua)?;
    {
        let mut world = ctx.borrow_mut();
        if !world.services.contains_key("StarterGui") {
            if let Some(starter_id) = world.nodes.first_live_id_of_class("StarterGui") {
                world.services.insert("StarterGui".into(), starter_id);
            }
        }
    }
    for service_class in [
        "StarterGui",
        "LogService",
        "PolicyService",
        "UserService",
        "Selection",
        "TeleportService",
    ] {
        let _ = ensure_local_service_node(ctx, service_class);
        world::register_keyed_getter(ctx, service_class, local_service_member_getter);
    }
    with_workspace_runtime_state(lua, ctx, |_| {});
    let _ = ensure_log_listener(lua, ctx)?;
    for (name, warning) in [("print", false), ("warn", true)] {
        let weak = Rc::downgrade(ctx);
        lua.globals().set(
            name,
            lua.create_function(move |lua, args: mlua::Variadic<Value>| {
                let stringify: mlua::Function = lua.globals().get("tostring")?;
                let mut text = Vec::new();
                for (index, value) in args.into_iter().enumerate() {
                    if index != 0 {
                        text.push(b' ');
                    }
                    let rendered = stringify.call::<mlua::LuaString>(value)?;
                    text.extend_from_slice(&rendered.as_bytes());
                }
                // Roblox (checked): spaces between values, NUL bytes dropped.
                text.retain(|&byte| byte != 0);
                if let Some(ctx) = weak.upgrade() {
                    let msg_type = if warning {
                        "MessageWarning"
                    } else {
                        "MessageOutput"
                    };
                    let ts = unix_timestamp_secs();
                    let log_id = ensure_log_listener(lua, &ctx)?;
                    // Roblox (checked): delivered (and added to the history)
                    // once the scheduler's queue runs dry.
                    if let Some(ref lid) = log_id {
                        if super::source_helpers::queue_message_out(lua, &ctx, lid, &text, msg_type) {
                            return Ok(());
                        }
                    }
                    let listener_active = if let Some(ref lid) = log_id {
                        lua.app_data_ref::<super::signals::SignalHubRef>().is_some()
                            && lua.app_data_ref::<super::scheduler::SchedulerRef>().is_some()
                            && super::signals::owned_status(
                                lua,
                                &ctx,
                                lid,
                                "MessageOut",
                                LOG_LISTENER_OWNER,
                            )?
                            .is_some_and(|(connected, enabled)| connected && enabled)
                    } else {
                        false
                    };
                    with_log_service_state(lua, &ctx, |state| {
                        push_log_entry(state, &text, msg_type, ts);
                        if listener_active {
                            state.skip_owned_deliveries =
                                state.skip_owned_deliveries.saturating_add(1);
                        }
                    });
                    if let Some(lid) = log_id {
                        if lua.app_data_ref::<super::signals::SignalHubRef>().is_some()
                            && lua.app_data_ref::<super::scheduler::SchedulerRef>().is_some()
                        {
                            ensure_enums(lua)?;
                            let item = super::enums::enum_item(lua, "MessageType", msg_type)?;
                            super::signals::fire(
                                lua,
                                &ctx,
                                &lid,
                                "MessageOut",
                                MultiValue::from_vec(vec![
                                    Value::String(lua.create_string(&text)?),
                                    Value::UserData(item),
                                    Value::Nil,
                                ]),
                            )?;
                        }
                    }
                }
                Ok(())
            })?,
        )?;
    }
    world::register_keyed_getter(ctx, "MessageOut", log_service_signal_getter);
    world::register_method(ctx, "LogService", "GetLogHistory", log_get_history);
    world::register_method(ctx, "LogService", "ClearOutput", log_clear_output);
    world::register_method(
        ctx,
        "PolicyService",
        "GetPolicyInfoForPlayerAsync",
        policy_get_info,
    );
    world::register_method(
        ctx,
        "UserService",
        "GetUserInfosByUserIdsAsync",
        user_get_infos,
    );
    world::register_method(ctx, "GuiService", "SetMenuIsOpen", gui_service_set_menu_is_open);
    for (key, getter) in [
        ("MenuIsOpen", gui_service_menu_is_open as world::Getter),
        ("PreferredTransparency", gui_service_preferred_transparency),
        ("ReducedMotionEnabled", gui_service_reduced_motion),
        ("AutoSelectGuiEnabled", gui_service_auto_select),
        ("GuiNavigationEnabled", gui_service_navigation_enabled),
        ("SelectedObject", gui_service_selected_object),
        ("MenuOpened", gui_service_menu_opened_signal),
        ("MenuClosed", gui_service_menu_closed_signal),
    ] {
        world::register_getter(ctx, key, getter);
    }
    for key in [
        "MenuIsOpen",
        "PreferredTransparency",
        "ReducedMotionEnabled",
        "AutoSelectGuiEnabled",
        "GuiNavigationEnabled",
        "SelectedObject",
    ] {
        world::register_keyed_setter(ctx, key, gui_service_setter);
    }
    for (name, method) in [
        ("BindAction", cas_bind_action as world::Method),
        ("BindActionAtPriority", cas_bind_action_priority),
        ("BindActionToInputTypes", cas_bind_action_types),
        ("UnbindAction", cas_unbind_action),
        ("UnbindAllActions", cas_unbind_all_actions),
        ("GetBoundActionInfo", cas_get_bound_info),
        ("GetAllBoundActionInfo", cas_get_all_bound_info),
        ("SetTitle", cas_set_title),
        ("SetDescription", cas_set_description),
        ("SetImage", cas_set_image),
        ("SetPosition", cas_set_position),
        ("GetButton", cas_get_button),
    ] {
        world::register_method(ctx, "ContextActionService", name, method);
    }
    for key in ["LocalToolEquipped", "LocalToolUnequipped"] {
        world::register_keyed_getter(ctx, key, cas_signal_getter);
        world::register_keyed_setter(ctx, key, cas_readonly_setter);
    }
    for (name, method) in [
        ("Get", selection_get as world::Method),
        ("Set", selection_set),
        ("Add", selection_add),
        ("Remove", selection_remove),
    ] {
        world::register_method(ctx, "Selection", name, method);
    }
    install_selection_remove_dispatch(lua, ctx)?;
    world::register_keyed_getter(ctx, "SelectionChanged", selection_signal_getter);
    world::register_keyed_setter(ctx, "SelectionChanged", selection_readonly_setter);
    world::register_method(
        ctx,
        "SoundService",
        "PlayLocalSound",
        sound_service_play_local_sound,
    );
    for key in [
        "AmbientReverb",
        "DistanceFactor",
        "DopplerScale",
        "RolloffScale",
        "RespectFilteringEnabled",
    ] {
        world::register_keyed_getter(ctx, key, sound_service_getter);
        world::register_keyed_setter(ctx, key, sound_service_setter);
    }
    world::register_getter(ctx, "Played", sound_fallback_played_getter);
    world::register_getter(ctx, "IsPlaying", sound_fallback_is_playing_getter);
    world::register_getter(ctx, "IsPaused", sound_fallback_is_paused_getter);
    super::material_service::install(ctx);
    let runtime_version = lua.create_function(|_, args: MultiValue| {
        if !args.is_empty() {
            return Err(mlua::Error::RuntimeError(
                "version takes no arguments".into(),
            ));
        }
        // Roblox's version() is the client build ("0.748.0.7481526").
        Ok(crate::client_version::current_version())
    })?;
    lua.globals().set("version", runtime_version.clone())?;
    lua.globals().set("Version", runtime_version)?;
    world::register_keyed_getter(ctx, "LocalPlayer", player_local_player);
    world::register_method(ctx, "DataModel", "IsLoaded", datamodel_is_loaded);
    world::register_method(ctx, "DataModel", "BindToClose", dm_bind_to_close);
    world::register_method(ctx, "DataModel", "GetJobsInfo", dm_get_jobs_info);
    for (name, method) in [
        ("UserOwnsGamePassAsync", mps_owns_gamepass as world::Method),
        ("PlayerOwnsAsset", mps_player_owns_asset),
        ("PlayerOwnsAssetAsync", mps_player_owns_asset_async),
        ("PlayerOwnsBundle", mps_player_owns_bundle),
        ("PlayerOwnsBundleAsync", mps_player_owns_bundle_async),
        ("GetProductInfo", mps_get_product_info),
        ("GetProductInfoAsync", mps_get_product_info_async),
        ("GetDeveloperProductsAsync", mps_get_dev_products),
        ("PromptPurchase", mps_prompt_purchase),
        ("PromptGamePassPurchase", mps_prompt_gamepass_purchase),
        ("PromptProductPurchase", mps_prompt_product_purchase),
        ("PromptBundlePurchase", mps_prompt_bundle_purchase),
        ("PromptPremiumPurchase", mps_prompt_premium_purchase),
    ] {
        world::register_method(ctx, "MarketplaceService", name, method);
    }
    for key in [
        "PromptPurchaseFinished",
        "PromptGamePassPurchaseFinished",
        "PromptProductPurchaseFinished",
        "PromptBundlePurchaseFinished",
        "PromptPremiumPurchaseFinished",
    ] {
        world::register_keyed_getter(ctx, key, marketplace_service_signal_getter);
        world::register_keyed_setter(ctx, key, marketplace_service_readonly_setter);
    }
    for (name, method) in [
        ("UserHasBadgeAsync", badge_user_has_async as world::Method),
        ("UserHasBadge", badge_user_has),
        ("GetBadgeInfoAsync", badge_get_info),
    ] {
        world::register_method(ctx, "BadgeService", name, method);
    }
    for (name, method) in [
        ("GetGroupsAsync", group_get_groups as world::Method),
        ("GetGroupInfoAsync", group_get_info),
    ] {
        world::register_method(ctx, "GroupService", name, method);
    }
    for (name, method) in [
        ("GetMinutesAfterMidnight", lighting_get_minutes as world::Method),
        ("getMinutesAfterMidnight", lighting_get_minutes_lower),
        ("SetMinutesAfterMidnight", lighting_set_minutes),
        ("setMinutesAfterMidnight", lighting_set_minutes_lower),
        ("GetSunDirection", lighting_get_sun_dir),
        ("GetMoonDirection", lighting_get_moon_dir),
        ("GetMoonPhase", lighting_get_moon_phase),
    ] {
        world::register_method(ctx, "Lighting", name, method);
    }
    for key in [
        "ClockTime",
        "TimeOfDay",
        "GeographicLatitude",
        "LightingChanged",
    ] {
        world::register_keyed_getter(ctx, key, lighting_property_getter);
        world::register_keyed_setter(ctx, key, lighting_property_setter);
    }
    for (name, method) in [
        ("FilterStringAsync", chat_filter_async as world::Method),
        ("FilterStringForBroadcast", chat_filter_broadcast),
        ("CanUserChatAsync", chat_can_user),
        ("CanUsersChatAsync", chat_can_users),
        ("Chat", chat_bubble),
        ("ChatLocal", chat_bubble_local),
    ] {
        world::register_method(ctx, "Chat", name, method);
    }
    world::register_keyed_getter(ctx, "Chatted", chat_signal_getter);
    world::register_keyed_setter(ctx, "Chatted", chat_readonly_setter);
    for (name, method) in [
        ("CanSendGameInviteAsync", social_can_send_invite as world::Method),
        ("PromptGameInvite", social_prompt_invite),
    ] {
        world::register_method(ctx, "SocialService", name, method);
    }
    world::register_keyed_getter(ctx, "GameInvitePromptClosed", social_service_signal_getter);
    world::register_keyed_setter(ctx, "GameInvitePromptClosed", social_service_readonly_setter);
    for (name, method) in [
        ("SearchCatalog", avatar_search_catalog as world::Method),
        ("SearchCatalogAsync", avatar_search_catalog_async),
    ] {
        world::register_method(ctx, "AvatarEditorService", name, method);
    }
    for (name, method) in [
        ("RegisterCollisionGroup", phys_register_group as world::Method),
        ("UnregisterCollisionGroup", phys_unregister_group),
        ("RenameCollisionGroup", phys_rename_group),
        ("IsCollisionGroupRegistered", phys_is_registered),
        ("GetRegisteredCollisionGroups", phys_get_registered),
        ("CollisionGroupSetCollidable", phys_set_collidable),
        ("CollisionGroupsAreCollidable", phys_are_collidable),
        ("GetMaxCollisionGroups", phys_get_max_groups),
    ] {
        register_method_if_absent(ctx, "PhysicsService", name, method);
    }
    for (name, method) in [
        ("GetPlayers", players_get_players as world::Method),
        ("getPlayers", players_get_players_lower),
        ("players", players_players),
        ("GetPlayerByUserId", players_by_user_id),
        ("GetUserThumbnailAsync", players_thumbnail),
        ("GetPlayerFromCharacter", players_from_character),
    ] {
        world::register_method(ctx, "Players", name, method);
    }
    world::register_method(ctx, "Player", "DistanceFromCharacter", player_distance);
    world::register_method(ctx, "Player", "Kick", player_kick);
    world::register_method(ctx, "Player", "GetMouse", player_mouse);
    for (name, method) in [
        ("GetNetworkPing", player_network_ping as world::Method),
        ("IsFriendsWith", player_is_friends_with),
        ("IsInGroup", player_is_in_group),
        ("GetRankInGroup", player_get_rank_in_group),
        ("GetRoleInGroup", player_get_role_in_group),
        ("HasAppearanceLoaded", player_has_appearance_loaded),
        ("ClearCharacterAppearance", player_clear_appearance),
    ] {
        world::register_method(ctx, "Player", name, method);
    }
    world::register_keyed_getter(ctx, "OnTeleport", player_on_teleport_getter);
    world::register_keyed_setter(ctx, "OnTeleport", player_on_teleport_readonly_setter);
    for key in [
        "RespawnTime",
        "MaxPlayers",
        "PreferredPlayers",
        "CharacterAutoLoads",
    ] {
        world::register_keyed_getter(ctx, key, players_fallback_getter);
        world::register_keyed_setter(ctx, key, players_property_setter);
    }
    for (name, method) in [
        ("Teleport", tp_teleport as world::Method),
        ("TeleportToPlaceInstance", tp_teleport_to_instance),
        ("TeleportToPrivateServer", tp_teleport_to_private),
        ("TeleportAsync", tp_teleport_async),
        ("TeleportPartyAsync", tp_teleport_party_async),
        ("GetLocalPlayerTeleportData", tp_get_local_data),
        ("SetTeleportSetting", tp_set_setting),
        ("GetTeleportSetting", tp_get_setting),
        ("SetTeleportGui", tp_set_gui),
        ("GetTeleportGui", tp_get_gui),
        ("GetArrivingTeleportGui", tp_get_arriving_gui),
    ] {
        world::register_method(ctx, "TeleportService", name, method);
    }
    for key in ["TeleportInitFailed", "LocalPlayerArrivedFromTeleport"] {
        world::register_keyed_getter(ctx, key, teleport_service_signal_getter);
        world::register_keyed_setter(ctx, key, teleport_service_readonly_setter);
    }
    world::register_method(ctx, "TeleportOptions", "SetTeleportData", tp_opts_set_data);
    world::register_method(ctx, "TeleportOptions", "GetTeleportData", tp_opts_get_data);
    for (name, method) in [
        ("GetServerTimeNow", ws_server_time_now as world::Method),
        ("GetRealPhysicsFPS", ws_real_physics_fps),
        ("GetNumAwakeParts", ws_num_awake_parts),
        ("GetPhysicsThrottling", ws_physics_throttling),
    ] {
        world::register_method(ctx, "Workspace", name, method);
    }
    world::register_method(ctx, "PlayerGui", "SetTopbarTransparency", playergui_set_topbar_transparency);
    world::register_method(ctx, "PlayerGui", "GetTopbarTransparency", playergui_get_topbar_transparency);
    for key in ["DistributedGameTime", "FallenPartsDestroyHeight"] {
        world::register_keyed_getter(ctx, key, workspace_property_getter);
        world::register_keyed_setter(ctx, key, workspace_property_setter);
    }
    world::register_method(ctx, "HttpService", "JSONEncode", http_json_encode);
    world::register_method(ctx, "HttpService", "JSONDecode", http_json_decode);
    world::register_method(ctx, "HttpService", "GenerateGUID", http_generate_guid);
    world::register_method(ctx, "HttpService", "UrlEncode", http_url_encode);
    for (name, method) in [
        ("SetCoreGuiEnabled", starter_set_core_gui_enabled as world::Method),
        ("GetCoreGuiEnabled", starter_get_core_gui_enabled),
        ("SetCore", starter_set_core),
        ("GetCore", starter_get_core),
    ] {
        world::register_method(ctx, "StarterGui", name, method);
    }
    world::register_keyed_getter(ctx, "CoreGuiChangedSignal", starter_gui_signal_getter);
    for key in ["InstanceCount", "PrimitivesCount"] {
        world::register_keyed_getter(ctx, key, stats_count_getter);
    }
    world::register_method(
        ctx,
        "TextService",
        "GetTextSize",
        text_service_get_text_size,
    );
    world::register_method(ctx, "TestService", "Message", test_service_message);
    world::register_method(ctx, "Players", "GetFriendsAsync", players_get_friends_async);
    world::register_method(ctx, "AssetService", "GetGamePlacesAsync", asset_get_game_places_async);
    world::register_method(ctx, "Player", "GetFriendsOnline", player_get_friends_online);
    world::register_method(ctx, "Chat", "SetBubbleChatSettings", chat_set_bubble_chat_settings);
    world::register_method(ctx, "VoiceChatService", "IsVoiceEnabledForUserIdAsync", voice_is_enabled_for_user);
    for (name, method) in [
        ("GetTranslatorForPlayer", loc_translator as world::Method),
        ("GetTranslatorForPlayerAsync", loc_translator_async),
        ("GetCorescriptLocalizations", loc_corescript),
        ("GetTableEntries", loc_entries),
        ("GetIsLoadingInternalTranslations", loc_loading),
        ("StartTextScraper", loc_scrape),
        ("SetRobloxLocaleId", loc_locale),
        ("GetTranslatorForLocaleAsync", loc_translator_locale),
    ] {
        world::register_method(ctx, "LocalizationService", name, method);
    }
    for (name, method) in [
        ("GetEntries", loctable_get_entries as world::Method),
        ("SetEntries", loctable_set_entries),
        ("GetTranslator", loctable_get_translator),
    ] {
        world::register_method(ctx, "LocalizationTable", name, method);
    }
    for (name, method) in [
        ("SetEntryValue", loctable_setentryvalue as world::Method),
        ("RemoveEntryValue", loctable_removeentryvalue as world::Method),
        ("SetEntryKey", loctable_setentrykey as world::Method),
        ("SetEntrySource", loctable_setentrysource as world::Method),
        ("SetEntryContext", loctable_setentrycontext as world::Method),
        ("SetEntryExample", loctable_setentryexample as world::Method),
        ("RemoveEntry", loctable_removeentry as world::Method),
        ("RemoveKey", loctable_removekey as world::Method),
        ("RemoveTargetLocale", loctable_removetargetlocale as world::Method),
    ] {
        world::register_method(ctx, "LocalizationTable", name, method);
    }
    for (name, method) in [
        ("Translate", translator_translate as world::Method),
        ("FormatByKey", translator_format),
        ("RobloxOnlyTranslate", translator_roblox),
    ] {
        world::register_method(ctx, "Translator", name, method);
    }
    for (name, method) in [
        ("IsClient", run_is_client as world::Method),
        ("IsServer", run_is_server),
        ("IsStudio", run_is_studio),
        ("IsEdit", run_is_edit),
        ("IsRunMode", run_is_run_mode),
        ("IsRunning", run_is_running),
        ("GetPredictionStatus", run_prediction_status),
        ("GetPhysicsStepId", run_physics_step),
        ("GetRobloxVersion", run_version),
        ("GetCoreScriptVersion", run_core_version),
        ("GetRobloxClientChannel", run_channel),
        ("Get3dRenderingEnabled", run_get_3d_rendering),
        ("Set3dRenderingEnabled", run_set_3d_rendering),
        ("GetRobloxGuiFocused", run_gui_focused),
        ("SetRobloxGuiFocused", run_set_gui_focused),
        ("getThrottleFramerateEnabled", run_throttle),
        ("setThrottleFramerateEnabled", run_set_throttle),
        ("IsResimulating", run_resimulating),
        ("IsTeamTest", run_team_test),
        ("IsTeamCreateViewer", run_team_viewer),
        ("GetControlAndVariantRolloutFlags", run_rollout),
        ("GetRobloxClientIxpEnrolledExperiments", run_ixp),
        ("GetTotalScriptPlusExecutionTime", run_script_time),
        ("Pause", run_noop),
        ("Run", run_noop),
        ("Stop", run_noop),
        ("Reset", run_noop),
        ("SetPredictionMode", run_noop),
        ("BindToSimulation", run_bind_simulation),
        ("BindToSimulationParallel", run_bind_simulation),
        ("BindToAnimation", run_bind_animation),
        ("BindToAnimationParallel", run_bind_animation),
    ] {
        world::register_method(ctx, "RunService", name, method);
    }
    for key in ["FrameNumber", "RunState", "RobloxGuiFocusedChanged"] {
        world::register_keyed_getter(ctx, key, run_service_getter);
    }
    for key in ["FrameNumber", "RunState"] {
        world::register_keyed_setter(ctx, key, run_service_readonly_setter);
    }
    for (name, method) in [
        ("GetTeams", teams_get as world::Method),
        ("getTeams", teams_get),
        ("RebalanceTeams", teams_rebalance),
    ] {
        world::register_method(ctx, "Teams", name, method);
    }
    for (name, method) in [
        ("IsDefaultLoadingGuiRemoved", replicated_first_removed as world::Method),
        ("IsFinishedReplicating", replicated_first_finished),
        ("RemoveDefaultLoadingScreen", replicated_first_remove_loading),
        ("SetDefaultLoadingGuiRemoved", replicated_first_set_removed),
    ] {
        world::register_method(ctx, "ReplicatedFirst", name, method);
    }
    for (name, method) in [
        ("Preload", content_preload as world::Method),
        ("PreloadAsync", content_preload_async),
        ("GetFailedRequests", content_failed),
        ("GetDetailedFailedRequests", content_failed_detailed),
        ("GetAssetFetchStatus", content_status),
        ("RegisterDefaultEncryptionKey", content_register_default),
        ("RegisterSessionEncryptedAsset", content_register_session_asset),
        ("RegisterEncryptedAsset", content_register_asset),
        ("UnregisterDefaultEncryptionKey", content_unregister_default),
        ("UnregisterEncryptedAsset", content_unregister_asset),
        ("ListEncryptedAssets", content_list_encrypted),
        ("SetBaseUrl", content_set_base_url),
    ] {
        world::register_method(ctx, "ContentProvider", name, method);
    }
    for (name, method) in [
        ("AddTag", collection_add_tag as world::Method),
        ("RemoveTag", collection_remove_tag),
        ("HasTag", collection_has_tag),
        ("GetTags", collection_get_tags),
        ("GetTagged", collection_get_tagged),
        ("GetAllTags", collection_get_all_tags),
        ("GetInstanceAddedSignal", collection_added_signal),
        ("GetInstanceRemovedSignal", collection_removed_signal),
    ] {
        world::register_method(ctx, "CollectionService", name, method);
    }
    for (name, method) in [
        ("AddTag", instance_add_tag as world::Method),
        ("RemoveTag", instance_remove_tag),
        ("HasTag", instance_has_tag),
        ("GetTags", instance_get_tags),
    ] {
        world::register_method(ctx, "Instance", name, method);
    }
    world::register_method(ctx, "Debris", "AddItem", debris_add_item);
    world::register_method(ctx, "Debris", "addItem", debris_add_item);
    world::register_method(ctx, "StatsItem", "GetValue", stats_get_value);
    world::register_method(ctx, "StatsItem", "GetValueString", stats_get_value_string);
    world::register_getter(ctx, "Network", stats_network);
    let weak = Rc::downgrade(ctx);
    let stats = lua.create_function(move |lua, _: MultiValue| {
        let ctx = weak
            .upgrade()
            .ok_or_else(|| mlua::Error::RuntimeError("world has been released".into()))?;
        let id = ctx.borrow().services.get("Stats").cloned();
        if let Some(id) = id {
            let valid = {
                let world = ctx.borrow();
                world.nodes.class_name(&id) == Some("Stats") && world.nodes.is_live(&id)
            };
            if !valid {
                return Err(mlua::Error::RuntimeError(
                    "Stats service is unavailable".into(),
                ));
            }
            return world::instance(lua, &ctx, &id);
        }
        world::ensure_client_service(lua, &ctx, "Stats")
    })?;
    lua.globals().set("Stats", stats.clone())?;
    lua.globals().set("stats", stats)?;
    for property in [
        "MouseSensitivity",
        "GamepadCameraSensitivity",
        "CameraYInverted",
        "IsUsingCameraYInverted",
        "IsUsingGamepadCameraSensitivity",
        "VignetteEnabled",
        "VRSmoothRotationEnabled",
        "VRThirdPersonFollowCamEnabled",
        "Fullscreen",
        "MasterVolume",
        "ComputerCameraMovementMode",
        "ComputerMovementMode",
        "TouchCameraMovementMode",
        "TouchMovementMode",
        "ControlMode",
        "RotationType",
    ] {
        world::register_keyed_setter(ctx, property, client_setting_setter);
        world::register_keyed_getter(ctx, property, client_setting_getter);
    }
    for (name, method) in [
        ("GetCameraYInvertValue", game_settings_int as world::Method),
        ("GetDefaultFramerateCap", game_settings_cap),
        ("GetOnboardingCompleted", game_settings_onboarding),
        ("GetTutorialState", game_settings_true),
        ("InFullScreen", game_settings_fullscreen),
        ("InStudioMode", game_settings_false),
        ("ResetOnboardingCompleted", game_settings_noop),
        ("SetCameraYInvertVisible", game_settings_noop),
        ("SetGamepadCameraSensitivityVisible", game_settings_noop),
        ("SetOnboardingCompleted", game_settings_noop),
        ("SetTutorialState", game_settings_noop),
    ] {
        world::register_method(ctx, "UserGameSettings", name, method);
    }
    let weak = std::rc::Rc::downgrade(ctx);
    lua.globals().set(
        "UserSettings",
        lua.create_function(move |lua, args: MultiValue| {
            let ctx = weak
                .upgrade()
                .ok_or_else(|| mlua::Error::RuntimeError("world has been released".into()))?;
            let mut out = game_settings(lua, &ctx, "", args)?.into_iter();
            Ok(out.next().unwrap_or(Value::Nil))
        })?,
    )?;
    for (name, class) in [
        ("settings", "GlobalSettings"),
        ("PluginManager", "PluginManager"),
    ] {
        let weak = Rc::downgrade(ctx);
        lua.globals().set(
            name,
            lua.create_function(move |lua, args: MultiValue| {
                // Roblox (checked on a server): a game script may call neither:
                // "The current thread cannot call 'settings' (lacking capability Plugin)".
                if !super::scheduler::has_capability(lua, "Plugin") {
                    return Err(mlua::Error::RuntimeError(format!(
                        "The current thread cannot call '{name}' (lacking capability Plugin)"
                    )));
                }
                if !args.is_empty() {
                    return Err(mlua::Error::RuntimeError(format!(
                        "{name} takes no arguments"
                    )));
                }
                let ctx = weak
                    .upgrade()
                    .ok_or_else(|| mlua::Error::RuntimeError("world has been released".into()))?;
                world::ensure_engine_global_node(lua, &ctx, class)
            })?,
        )?;
    }
    for (name, unavailable) in [
        (
            "GetFFlag",
            "engine flag values are unavailable in this local runtime",
        ),
        (
            "GetFVariable",
            "engine variable values are unavailable in this local runtime",
        ),
    ] {
        world::register_method_closure(ctx, "GlobalSettings", name, move |_, _, _, args| {
            if !matches!(args.front(), Some(Value::String(_))) {
                return Err(mlua::Error::RuntimeError(format!(
                    "{name} expects a string"
                )));
            }
            Err(mlua::Error::RuntimeError(unavailable.into()))
        });
    }
    for name in ["CreatePlugin", "ExportPlace", "ExportSelection"] {
        world::register_method_closure(ctx, "PluginManager", name, |_, _, _, _| {
            Err(mlua::Error::RuntimeError(
                "PluginSecurity is unavailable in this local runtime".into(),
            ))
        });
    }
    Ok(())
}
