//! the rust-owned engine and host around the official luau vm.
//! rust-host is the default; the old host is an explicit comparison build.

pub use rove_runtime_sys::mlua as lua_api;

pub mod actor_io;
mod utf8_ext;
mod smooth_damp;
pub mod actor_shadow;
mod actor_movement;
pub mod actors;
pub(crate) mod arg_cast;
pub(crate) mod attribute_events;
pub(crate) mod property_events;
pub mod bindables;
pub mod camera;
pub mod cframe;
pub(crate) mod collection_events;
pub(crate) mod curves;
pub mod closures;
pub mod drawing;
pub mod enums;
pub mod errors;
pub(crate) mod frame_phases;
pub mod geometry;
pub mod gui;
pub mod host_io_bindings;
pub(crate) mod hierarchy_events;
pub(crate) mod humanoid_health;
pub(crate) mod humanoid_state;
pub(crate) mod client_replication;
pub mod idle;
pub mod input;
pub mod instance_cache;
pub mod instance_helpers;
pub mod integrity;
pub mod interactions;
pub(crate) mod joint_graph;
pub mod lifecycle;
pub mod misc_values;
pub(crate) mod ctor_args;
mod color3_ctors;
mod compat_members;
pub mod movement;
pub mod numeric;
pub mod pathfinding;
pub mod playback;
pub(crate) mod player_lifecycle;
pub(crate) mod program_context;
pub mod remotes;
pub mod input_actions;
pub mod render_steps;
pub mod scheduler;
pub mod script_threads;
pub mod sequences;
mod signal_lib;
pub mod service_requests;
pub mod services;
mod material_service;
mod material_history;
mod assembly_history;
pub mod session;
pub mod shared_tables;
pub mod signals;
pub mod source_helpers;
mod runtime_identity;
mod script_bytes;
mod decompile_binding;
mod reflected_signals;
mod reflection;
mod callback_members;
mod method_security;
mod encoding_service;
mod saved_properties;
mod audio_attenuation;
mod authored_budget;
pub mod standalone;
pub mod temporal;
pub mod value_types;
pub mod values;
pub mod property_map;
pub mod small_map;
pub mod world;
pub(crate) mod web_lookup;
pub(crate) mod world_aliases;

pub fn install_bindings(lua: &mlua::Lua, ctx: &world::WorldRef) -> mlua::Result<()> {
    runtime_identity::install(lua, ctx)?;
    errors::install(lua)?;
    integrity::install(lua)?;
    enums::install(lua)?;
    enums::warm_api_tables();
    numeric::install(lua)?;
    cframe::install(lua)?;
    closures::install(lua)?;
    frame_phases::install(lua)?;
    value_types::install(lua)?;
    sequences::install(lua)?;
    temporal::install(lua)?;
    signals::install(lua, ctx)?;
    idle::install(lua, ctx)?;
    world::install(lua, ctx)?;
    frame_phases::install_world(ctx);
    curves::install(ctx);
    bindables::install(lua, ctx)?;
    callback_members::install(lua, ctx)?;
    misc_values::install(lua, ctx)?;
    geometry::install(lua, ctx)?;
    movement::install(lua, ctx)?;
    joint_graph::install(ctx);
    input::install(lua, ctx)?;
    render_steps::install(lua, ctx)?;
    input_actions::install(lua, ctx)?;
    gui::install(lua, ctx)?;
    camera::install(lua, ctx)?;
    drawing::install(lua, ctx)?;
    playback::install(lua, ctx)?;
    services::install(lua, ctx)?;
    compat_members::install(ctx);
    pathfinding::install(lua, ctx)?;
    service_requests::install(lua, ctx)?;
    source_helpers::install(lua, ctx)?;
    if let Ok(mlua::Value::Function(f)) = lua.globals().raw_get::<mlua::Value>("GetObjects") {
        closures::set_cname(lua, &f, "GetObjects")?;
        lua.globals().set("getobjects", f)?;
    }
    signal_lib::install(lua)?;
    decompile_binding::install(lua, ctx)?;
    host_io_bindings::install(lua, ctx)?;
    remotes::install(lua, ctx)?;
    instance_helpers::install(lua, ctx)?;
    interactions::install(lua, ctx)?;
    reflected_signals::install(lua, ctx)?;
    reflection::install(lua, ctx)?;
    encoding_service::install(ctx);
    saved_properties::install_emotes(ctx);
    audio_attenuation::install(ctx);
    shared_tables::install(lua, ctx, shared_tables::SharedTableRegistry::default())?;
    lifecycle::install(lua, ctx)?;
    script_bytes::install(lua, ctx)?;
    script_threads::install(lua)?;
    utf8_ext::install(lua)?;
    // Roblox's deprecated global spellings, still present there: Game,
    // Workspace, Wait, Delay, Spawn, ypcall, elapsedTime and ElapsedTime.
    // The API dump tables behind Roblox's member and type checks load once
    // per process; do it here rather than inside a script's time budget.
    let _ = (enums::api_known(), enums::api_property_type("Part", "Size"), enums::api_class_is_service("Workspace"));
    install_legacy_globals(lua)?;
    // Roblox locks the string metatable: getmetatable("") is
    // "The metatable is locked" (indexing strings still works).
    if let Ok(Some(mt)) = lua.load("return getmetatable('')").eval::<Option<mlua::Table>>() {
        let readonly = mt.is_readonly();
        mt.set_readonly(false);
        mt.raw_set("__metatable", "The metatable is locked")?;
        mt.set_readonly(readonly);
    }
    // Built-ins that Rove writes in Luau (task.wait, wait, spawn, delay,
    // require) become named C closures: debug.info showed their Rust source
    // path and line where Roblox reports "[C]", -1 and the name.
    let globals = lua.globals();
    if let Ok(task) = globals.get::<mlua::Table>("task") {
        if let Ok(mlua::Value::Function(f)) = task.get::<mlua::Value>("wait") {
            if f.info().what != "C" {
                task.set("wait", closures::wrap_builtin(lua, f, "wait")?)?;
            }
        }
    }
    let mut tables = vec![globals.clone()];
    if let Ok(getrenv) = globals.get::<mlua::Function>("getrenv") {
        if let Ok(renv) = getrenv.call::<mlua::Table>(()) {
            tables.push(renv);
        }
    }
    for table in &tables {
        for name in ["wait", "spawn", "delay", "require"] {
            if let Ok(mlua::Value::Function(f)) = table.raw_get::<mlua::Value>(name) {
                if f.info().what != "C" {
                    table.raw_set(name, closures::wrap_builtin(lua, f, name)?)?;
                }
            }
        }
    }
    // Built-ins report their names to debug.info / debug.getinfo, as in
    // Roblox (obfuscators check that print, Vector3.new ... look native).
    // Canonical names first, where one function sits under several keys.
    let debug: mlua::Table = globals.get::<Option<mlua::Table>>("debug")?.unwrap_or(lua.create_table()?);
    let canonical = lua.create_table()?;
    for key in ["getinfo", "getupvalue", "getupvalues", "setupvalue", "getmetatable", "setmetatable", "getregistry", "setstack", "validlevel", "getconstants", "getprotos", "getstack"] {
        if let Ok(v) = debug.raw_get::<mlua::Value>(key) {
            canonical.raw_set(key, v)?;
        }
    }
    closures::name_unnamed(lua, canonical)?;
    // Globals Roblox registers twice (stats / Stats, version / Version) are
    // separate functions there, each reporting its own key as its name.
    for pair in [["stats", "Stats"], ["version", "Version"]] {
        for key in pair {
            if let Ok(mlua::Value::Function(f)) = globals.raw_get::<mlua::Value>(key) {
                let one = lua.create_table()?;
                one.raw_set(key, f)?;
                closures::name_aliases(lua, one.clone())?;
                globals.raw_set(key, one.raw_get::<mlua::Value>(key)?)?;
            }
        }
    }
    closures::name_unnamed(lua, globals.clone())?;
    // Roblox's built-in libraries are read-only ("attempt to modify a
    // readonly table"); obfuscators such as Luraph test it. _G, shared and
    // the script environment stay writable.
    // So are the datatype tables (Luraph runs setmetatable(Instance, nil)
    // and expects it to fail).
    const READONLY: &[&str] = &[
        "string", "table", "math", "coroutine", "bit32", "buffer", "utf8", "os", "debug", "task", "vector",
        "Instance", "Vector3", "Vector2", "CFrame", "Color3", "UDim", "UDim2", "Rect", "Random", "BrickColor",
        "TweenInfo", "NumberRange", "NumberSequence", "NumberSequenceKeypoint", "ColorSequence",
        "ColorSequenceKeypoint", "Ray", "Region3", "Region3int16", "Vector2int16", "Vector3int16",
        "PhysicalProperties", "Faces", "Axes", "DateTime", "Font", "OverlapParams", "RaycastParams",
        "PathWaypoint", "Path2DControlPoint", "CatalogSearchParams", "DockWidgetPluginGuiInfo",
        "FloatCurveKey", "RotationCurveKey", "Content", "ValueCurveKey", "SecurityCapabilities", "SharedTable",
    ];
    let mut envs = vec![globals.clone()];
    if let Ok(getrenv) = globals.get::<mlua::Function>("getrenv") {
        if let Ok(renv) = getrenv.call::<mlua::Table>(()) {
            envs.push(renv);
        }
    }
    for env in &envs {
        for name in READONLY {
            if let Ok(library) = env.raw_get::<mlua::Table>(*name) {
                library.set_readonly(true);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "input_actions_tests.rs"]
mod input_actions_tests;
#[cfg(test)]
#[path = "size_probe_tests.rs"]
mod size_probe_tests;
#[cfg(test)]
#[path = "api_probe_tests.rs"]
mod api_probe_tests;
#[cfg(test)]
#[path = "../asset_crypto_live_tests.rs"]
mod asset_crypto_live_tests;
#[cfg(test)]
mod bindables_tests;
#[cfg(test)]
mod closures_tests;
#[cfg(test)]
mod errors_tests;
#[cfg(test)]
mod env_fidelity_tests;
#[cfg(test)]
mod host_io_tests;
#[cfg(test)]
mod host_tests;
#[cfg(test)]
mod instance_helpers_tests;
#[cfg(test)]
mod numeric_tests;
#[cfg(test)]
mod pathfinding_tests;
#[cfg(test)]
mod services_tests;
#[cfg(test)]
mod signals_tests;
#[cfg(test)]
mod world_tests;

fn install_legacy_globals(lua: &mlua::Lua) -> mlua::Result<()> {
    let globals = lua.globals();
    let mut envs = vec![globals.clone()];
    if let Ok(getrenv) = globals.get::<mlua::Function>("getrenv") {
        if let Ok(renv) = getrenv.call::<mlua::Table>(()) {
            envs.push(renv);
        }
    }
    let started = std::time::Instant::now();
    for env in &envs {
        for (alias, name) in [("Game", "game"), ("Workspace", "workspace"), ("ypcall", "pcall")] {
            if env.raw_get::<mlua::Value>(alias)?.is_nil() {
                let value = env.raw_get::<mlua::Value>(name)?;
                if !value.is_nil() {
                    env.raw_set(alias, value)?;
                }
            }
        }
        for (alias, name) in [("Wait", "wait"), ("Delay", "delay"), ("Spawn", "spawn")] {
            if env.raw_get::<mlua::Value>(alias)?.is_nil() {
                if let mlua::Value::Function(f) = env.raw_get::<mlua::Value>(name)? {
                    let copy = if f.info().what == "C" { f } else { closures::wrap_builtin(lua, f, alias)? };
                    env.raw_set(alias, copy)?;
                }
            }
        }
        for name in ["elapsedTime", "ElapsedTime"] {
            if env.raw_get::<mlua::Value>(name)?.is_nil() {
                env.raw_set(name, lua.create_function(move |_, ()| Ok(started.elapsed().as_secs_f64()))?)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod host_tests_unc_aliases {
    use serde_json::json;
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn getobjects_alias_preserves_rawequal_and_executor_isolation() {
        let world = Rc::new(RefCell::new(
            super::world::World::from_snapshot(
                &json!({"version":1,"sequence":0,"nodes":[{"id":"game","class_name":"DataModel","name":"Game","properties":{}}]}),
                None,
            )
            .unwrap(),
        ));
        let lua = mlua::Lua::new();
        super::install_bindings(&lua, &world).unwrap();
        lua.load(
            r#"
            assert(rawequal(getobjects, GetObjects))
            assert(iscclosure(getobjects) == true)
            assert(isexecutorclosure(getobjects) == true)
            assert(getrenv().getobjects == nil)
            assert(debug.info(GetObjects, "n") == "GetObjects")
        "#,
        )
        .exec()
        .unwrap();
    }
}
