//! Closure/environment compatibility for this process's pinned official Luau VM.
//! Layout-sensitive operations are delegated to adapters built with its headers.

use mlua::{Function, Lua, MultiValue, Table, Value};

#[path = "raw_vm_debug.rs"]
pub mod raw_vm_debug;
#[path = "vm_closures.rs"]
mod vm_closures;

fn err(message: &'static str) -> mlua::Error {
    mlua::Error::RuntimeError(message.to_owned())
}

fn function_env(lua: &Lua, function: &Function) -> mlua::Result<Table> {
    if function.info().what == "C" {
        return Ok(raw_vm_debug::stack_environment(lua, 0)?.unwrap_or_else(|| lua.globals()));
    }
    Ok(function.environment().unwrap_or(lua.globals()))
}

fn info_table(lua: &Lua, function: Function, current_line: i32) -> mlua::Result<Table> {
    let info = function.info();
    let table = lua.create_table()?;
    let is_c = info.what == "C";
    table.set("what", info.what)?;
    table.set("source", info.source.unwrap_or_default())?;
    table.set("short_src", info.short_src.unwrap_or_default())?;
    table.set("name", info.name.unwrap_or_default())?;
    table.set("namewhat", "")?;
    // Like Luau's lua_getinfo: C functions have no lines (-1). Host
    // functions carry an internal upvalue that Roblox builtins don't have.
    table.set("linedefined", if is_c { -1 } else { info.line_defined.map_or(0, |l| l as i64) })?;
    table.set("lastlinedefined", if is_c { -1 } else { info.last_line_defined.map_or(0, |l| l as i64) })?;
    table.set("currentline", current_line)?;
    let nups = if is_c { 0 } else { info.num_upvalues };
    table.set("nups", nups)?;
    table.set("nupvals", nups)?;
    // UNC names and Luau's own names for the same fields.
    table.set("numparams", info.num_params)?;
    table.set("nparams", info.num_params)?;
    table.set("is_vararg", u8::from(info.is_vararg))?;
    table.set("isvararg", u8::from(info.is_vararg))?;
    table.set("func", function)?;
    Ok(table)
}

fn integer_level(value: Value) -> mlua::Result<i32> {
    let number = match value {
        Value::Integer(value) => {
            return i32::try_from(value).map_err(|_| err("stack level out of range"));
        }
        Value::Number(value) => value,
        _ => return Err(err("stack level must be an integer")),
    };
    if !number.is_finite()
        || number.fract() != 0.0
        || number < i32::MIN as f64
        || number > i32::MAX as f64
    {
        return Err(err("stack level out of range"));
    }
    Ok(number as i32)
}

fn read_upvalue(lua: &Lua, function: Function, index: i32) -> mlua::Result<Value> {
    if index <= 0 {
        return Err(err("upvalue indices start at 1"));
    }
    let (value, found): (Value, bool) = unsafe {
        lua.exec_raw((function,), |state| {
            let function_slot = mlua::ffi::lua_gettop(state);
            let found = !mlua::ffi::lua_getupvalue(state, function_slot, index).is_null();
            if !found {
                mlua::ffi::lua_pushnil(state);
            }
            mlua::ffi::lua_pushboolean(state, if found { 1 } else { 0 });
            mlua::ffi::lua_remove(state, function_slot);
        })?
    };
    if found {
        Ok(value)
    } else {
        Err(err("upvalue index out of range"))
    }
}

fn resolve_upvalue_target(lua: &Lua, target: Value, api_name: &str) -> mlua::Result<Function> {
    let function = match target {
        Value::Function(function) => function,
        value @ (Value::Integer(_) | Value::Number(_)) => {
            let level = integer_level(value)?;
            if level < 0 {
                return Err(err("stack level must be nonnegative"));
            }
            raw_vm_debug::stack_function(lua, level)?
                .map(|(function, _)| function)
                .ok_or_else(|| err("stack level out of range"))?
        }
        _ => {
            return Err(mlua::Error::RuntimeError(format!(
                "{api_name} expects a function or stack level"
            )))
        }
    };
    // An engine (C) function's upvalues are Rove's own callback state, not
    // script values: never hand them out (or let them be replaced, which
    // crashes the next call).
    if function.info().what == "C" {
        return Err(err("interpreted Luau function required"));
    }
    Ok(function)
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let globals = lua.globals();

    // Luau's own getfenv is what Roblox runs (same results, same error text),
    // and it is one native frame: the host version below made nested
    // protected calls, so at the 20000-frame call-stack edge it overflowed
    // where Roblox's does not (Luraph probes exactly that edge).
    let native_getfenv = matches!(globals.raw_get::<Value>("getfenv")?, Value::Function(ref f) if f.info().what == "C");
    if !native_getfenv {
    globals.set(
        "getfenv",
        lua.create_function(|lua, target: Option<Value>| {
            match target.unwrap_or(Value::Integer(1)) {
                Value::Function(function) => {
                    let environment = function_env(lua, &function)?;
                    raw_vm_debug::mark_environment_unsafe(lua, environment.clone())?;
                    Ok(environment)
                }
                value @ (Value::Integer(_) | Value::Number(_)) => {
                    let level = integer_level(value)?;
                    if level < 0 {
                        return Err(err("invalid argument #1 to 'getfenv' (level must be non-negative)"));
                    }
                    let environment = if level == 0 {
                        raw_vm_debug::stack_environment(lua, level)?
                            .unwrap_or_else(|| lua.globals())
                    } else {
                        let (function, _) = raw_vm_debug::stack_function(lua, level)?
                            .ok_or_else(|| err("stack level out of range"))?;
                        function_env(lua, &function)?
                    };
                    raw_vm_debug::mark_environment_unsafe(lua, environment.clone())?;
                    Ok(environment)
                }
                _ => Err(err("getfenv expects a function or stack level")),
            }
        })?,
    )?;
    }

    globals.set(
        "setfenv",
        lua.create_function(
            |lua, (target, env): (Value, Table)| -> mlua::Result<MultiValue> {
                let mut result = MultiValue::new();
                match target {
                    Value::Function(function) => {
                        raw_vm_debug::mark_environment_unsafe(lua, env.clone())?;
                        if function.set_environment(env)? {
                            result.push_back(Value::Function(function));
                        } else {
                            return Err(err("'setfenv' cannot change environment of given object"));
                        }
                    }
                    value @ (Value::Integer(_) | Value::Number(_)) => {
                        let level = integer_level(value)?;
                        if level < 0 {
                            return Err(err("invalid argument #1 to 'setfenv' (level must be non-negative)"));
                        }
                        if level == 0 {
                            if raw_vm_debug::set_stack_environment(lua, level, env.clone())? {
                                // Luau's official setfenv(0, env) changes this thread and
                                // returns zero values.
                            } else {
                                return Err(err("could not set current thread environment"));
                            }
                        } else {
                            let (function, _) = raw_vm_debug::stack_function(lua, level)?
                                .ok_or_else(|| err("stack level out of range"))?;
                            if function.info().what == "C" {
                                return Err(err(
                                    "'setfenv' cannot change environment of given object",
                                ));
                            }
                            if !raw_vm_debug::set_stack_environment(lua, level, env)? {
                                return Err(err("could not set stack function environment"));
                            }
                            result.push_back(Value::Function(function));
                        }
                    }
                    _ => return Err(err("setfenv expects a function or stack level")),
                }
                Ok(result)
            },
        )?,
    )?;

    vm_closures::install(lua)?;
    let is_executor_closure: Function = globals.get("isexecutorclosure")?;
    globals.set("checkclosure", is_executor_closure.clone())?;
    globals.set("isourclosure", is_executor_closure)?;

    let get_upvalue = lua.create_function(|lua, (target, index): (Value, i32)| {
        let function = resolve_upvalue_target(lua, target, "getupvalue")?;
        // Luau pushes the requested upvalue as the result; the name pointer
        // is used only to distinguish an absent slot from a nil-valued slot.
        read_upvalue(lua, function, index)
    })?;
    mark_executor_closure(lua, &get_upvalue)?;
    globals.set("getupvalue", get_upvalue.clone())?;

    let debug: Table = globals.get("debug")?;
    let get_info = lua.create_function(|lua, target: Value| match target {
        Value::Function(function) => Ok(Value::Table(info_table(lua, function, -1)?)),
        value @ (Value::Integer(_) | Value::Number(_)) => {
            let level = integer_level(value)?;
            if level < 0 {
                return Err(err("stack level must be nonnegative"));
            }
            match raw_vm_debug::stack_function(lua, level)? {
                Some((function, line)) => Ok(Value::Table(info_table(lua, function, line)?)),
                None => Ok(Value::Nil),
            }
        }
        _ => Err(err("debug.getinfo expects a function or stack level")),
    })?;
    mark_executor_closure(lua, &get_info)?;
    debug.set("getinfo", get_info.clone())?;
    debug.set("getfuncinfo", get_info.clone())?;
    debug.set("getfunctioninfo", get_info.clone())?;
    globals.set("getinfo", get_info.clone())?;
    globals.set("getfuncinfo", get_info.clone())?;
    globals.set("getfunctioninfo", get_info)?;
    let debug_get_upvalue = lua.create_function(|lua, (target, index): (Value, i32)| {
        let function = resolve_upvalue_target(lua, target, "debug.getupvalue")?;
        read_upvalue(lua, function, index)
    })?;
    mark_executor_closure(lua, &debug_get_upvalue)?;
    debug.set("getupvalue", debug_get_upvalue)?;
    let get_upvalues = lua.create_function(|lua, target: Value| {
        let function = resolve_upvalue_target(lua, target, "debug.getupvalues")?;
        raw_vm_debug::upvalues(lua, function)
    })?;
    mark_executor_closure(lua, &get_upvalues)?;
    debug.set("getupvalues", get_upvalues.clone())?;
    debug.set("getupvals", get_upvalues.clone())?;
    debug.set("getupval", get_upvalue.clone())?;
    globals.set("getupvalues", get_upvalues.clone())?;
    globals.set("getupvals", get_upvalues)?;
    globals.set("getupval", get_upvalue)?;
    let setup_value =
        lua.create_function(|lua, (target, index, value): (Value, i32, Value)| {
            let function = resolve_upvalue_target(lua, target, "debug.setupvalue")?;
            if index <= 0 {
                return Err(err("upvalue indices start at 1"));
            }
            let found = unsafe {
                lua.exec_raw::<bool>((function, value), |state| {
                    let first_arg = mlua::ffi::lua_gettop(state) - 1;
                    let found = !mlua::ffi::lua_setupvalue(state, first_arg, index).is_null();
                    // Invalid slots may leave the assigned value on the raw stack.
                    // Reset to the pre-argument top before returning the result.
                    mlua::ffi::lua_settop(state, first_arg - 1);
                    mlua::ffi::lua_pushboolean(state, if found { 1 } else { 0 });
                })?
            };
            // Like debug.getupvalue: an index past the last upvalue is an error.
            if !found {
                return Err(err("upvalue index out of range"));
            }
            Ok(true)
        })?;
    mark_executor_closure(lua, &setup_value)?;
    debug.set("setupvalue", setup_value.clone())?;
    debug.set("setupval", setup_value.clone())?;
    debug.set("setupvals", setup_value.clone())?;
    globals.set("setupvalue", setup_value.clone())?;
    globals.set("setupval", setup_value.clone())?;
    globals.set("setupvals", setup_value)?;
    raw_vm_debug::install(lua)?;
    Ok(())
}

pub(super) fn mark_executor_closure(lua: &Lua, function: &Function) -> mlua::Result<()> {
    vm_closures::mark(lua, function)
}

pub(super) fn wrap_coroutine_entries(lua: &Lua) -> mlua::Result<()> {
    vm_closures::wrap_coroutines(lua)
}

/// Name unnamed host functions after their table keys (see vm_closures).
pub(super) fn name_unnamed(lua: &Lua, table: mlua::Table) -> mlua::Result<()> {
    vm_closures::name_unnamed(lua, table)
}
pub(super) fn name_aliases(lua: &Lua, table: mlua::Table) -> mlua::Result<()> {
    vm_closures::name_aliases(lua, table)
}

/// The C function returning a fresh copy of a native function (see vm_closures).
pub(super) fn clone_function(lua: &Lua) -> mlua::Result<mlua::Function> {
    vm_closures::clone_function(lua)
}

/// Name a native function in place (debug.info "n").
pub(super) fn set_cname(lua: &Lua, function: &mlua::Function, name: &str) -> mlua::Result<()> {
    vm_closures::set_cname(lua, function, name)
}

/// wrap_builtin with an argument validator (see vm_closures).
pub(super) fn wrap_builtin_checked(lua: &Lua, function: mlua::Function, check: mlua::Function, name: &str) -> mlua::Result<mlua::Function> {
    vm_closures::wrap_builtin_checked(lua, function, check, name)
}

/// Wrap a Luau-written built-in in a plain named C closure.
pub(super) fn wrap_builtin(lua: &Lua, function: mlua::Function, name: &str) -> mlua::Result<mlua::Function> {
    vm_closures::wrap_builtin(lua, function, name)
}

/// Mark a Luau closure and wrap it in a named, yield-capable C closure marked
/// as an executor closure so `iscclosure` and `isexecutorclosure` both hold.
pub(super) fn wrap_executor_builtin(
    lua: &Lua,
    function: mlua::Function,
    name: &str,
) -> mlua::Result<mlua::Function> {
    mark_executor_closure(lua, &function)?;
    let wrapped = wrap_builtin(lua, function, name)?;
    mark_executor_closure(lua, &wrapped)?;
    Ok(wrapped)
}

#[derive(Clone, Copy)]
pub(super) enum CoroutineHook {
    Create,
    Resume,
}

/// Register a function the native coroutine.create/wrap (Create) or
/// coroutine.resume/wrapped calls (Resume) run with the coroutine.
pub(super) fn add_coroutine_hook(lua: &Lua, kind: CoroutineHook, hook: mlua::Function) -> mlua::Result<()> {
    let key = match kind {
        CoroutineHook::Create => "Rove.CoroutineCreateHooks",
        CoroutineHook::Resume => "Rove.CoroutineResumeHooks",
    };
    let hooks = match lua.named_registry_value::<Option<mlua::Table>>(key)? {
        Some(hooks) => hooks,
        None => {
            let hooks = lua.create_table()?;
            lua.set_named_registry_value(key, hooks.clone())?;
            hooks
        }
    };
    hooks.raw_push(hook)?;
    wrap_coroutine_entries(lua)
}

/// task.wait as a native closure over the scheduler's yield marker.
pub(super) fn register_then_yield(lua: &Lua, register: mlua::Function, name: &str) -> mlua::Result<mlua::Function> {
    vm_closures::register_then_yield(lua, register, name)
}

pub(super) fn make_task_wait(lua: &Lua, marker: mlua::Value) -> mlua::Result<mlua::Function> {
    vm_closures::make_task_wait(lua, marker)
}
