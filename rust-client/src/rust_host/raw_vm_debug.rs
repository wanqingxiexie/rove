//! Debug helpers for the current Luau VM, with the low-level work in the VM bridge.

use mlua::{AnyUserData, Function, Lua, Table, Thread, UserData, Value, Variadic};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    time::Instant,
};

const PROFILE_MAX_DEPTH: usize = 128;
const PROFILE_MAX_LABEL_BYTES: usize = 256;
const PROFILE_MAX_LABELS: usize = 64;
const LUA_MEMORY_CATEGORIES: i32 = 256;

#[derive(Default)]
struct ProfileData {
    stack: Vec<ProfileSpan>,
    completed: u64,
    elapsed_seconds: f64,
    by_label: BTreeMap<String, (u64, f64)>,
    overflow_completed: u64,
    overflow_elapsed_seconds: f64,
}

struct ProfileSpan {
    label: String,
    started: Instant,
}

#[derive(Clone)]
struct ProfileStore(Table);

impl UserData for ProfileData {}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProfilerReport {
    pub completed: u64,
    pub elapsed_seconds: f64,
    pub by_label: BTreeMap<String, (u64, f64)>,
    pub overflow_completed: u64,
    pub overflow_elapsed_seconds: f64,
}

fn raw_registry(lua: &Lua) -> mlua::Result<Table> {
    unsafe {
        lua.exec_raw::<Table>((), |state| {
            mlua::ffi::lua_pushvalue(state, mlua::ffi::LUA_REGISTRYINDEX);
        })
    }
}

fn raw_get_metatable(lua: &Lua, target: Value) -> mlua::Result<Value> {
    unsafe {
        lua.exec_raw((target,), |state| {
            let slot = mlua::ffi::lua_gettop(state);
            if mlua::ffi::lua_getmetatable(state, slot) == 0 {
                mlua::ffi::lua_pushnil(state);
            }
            mlua::ffi::lua_remove(state, slot);
        })
    }
}

fn raw_set_metatable(lua: &Lua, target: Value, metatable: Option<Table>) -> mlua::Result<Value> {
    unsafe {
        lua.exec_raw((target, metatable), |state| {
            let target_slot = mlua::ffi::lua_gettop(state) - 1;
            mlua::ffi::lua_setmetatable(state, target_slot);
        })
    }
}

fn marked_function<A, R, F>(lua: &Lua, callback: F) -> mlua::Result<Function>
where
    A: mlua::FromLuaMulti,
    R: mlua::IntoLuaMulti,
    F: Fn(&Lua, A) -> mlua::Result<R> + 'static,
{
    let function = lua.create_function(callback)?;
    super::mark_executor_closure(lua, &function)?;
    Ok(function)
}

fn set_table_readonly(lua: &Lua, table: Table, readonly: bool) -> mlua::Result<()> {
    // A writable builtin library table can have its functions replaced, and
    // scripts' fastcalls would skip the replacement.
    let library = !readonly && is_builtin_library(lua, &table)?;
    unsafe {
        lua.exec_raw::<()>((table,), |state| {
            let slot = mlua::ffi::lua_gettop(state);
            mlua::ffi::lua_setreadonly(state, slot, if readonly { 1 } else { 0 });
            mlua::ffi::lua_setsafeenv(state, slot, 0);
            mlua::ffi::lua_setsafeenv(state, mlua::ffi::LUA_GLOBALSINDEX, 0);
            mlua::ffi::lua_remove(state, slot);
        })?;
    }
    if library {
        deoptimize_safe_environments(lua)?;
    }
    Ok(())
}

fn is_builtin_library(lua: &Lua, table: &Table) -> mlua::Result<bool> {
    let globals = lua.globals();
    for name in ["math", "string", "table", "bit32", "buffer", "vector", "utf8", "coroutine", "os"] {
        if let Value::Table(library) = globals.raw_get::<Value>(name)? {
            if library.to_pointer() == table.to_pointer() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let globals = lua.globals();
    let registry = raw_registry(lua)?;
    let debug: Table = globals.get("debug")?;
    let get_registry = marked_function(lua, |lua, ()| raw_registry(lua))?;
    globals.set("getregistry", get_registry.clone())?;
    globals.set("getreg", get_registry.clone())?;
    debug.set("getregistry", get_registry.clone())?;
    debug.set("getreg", get_registry)?;

    let get_metatable = marked_function(lua, |lua, target: Value| raw_get_metatable(lua, target))?;
    let set_metatable =
        marked_function(lua, |lua, (target, metatable): (Value, Option<Table>)| {
            raw_set_metatable(lua, target, metatable)
        })?;
    globals.set("getrawmetatable", get_metatable.clone())?;
    globals.set("setrawmetatable", set_metatable.clone())?;
    debug.set("getmetatable", get_metatable.clone())?;
    debug.set("getrawmetatable", get_metatable)?;
    debug.set("setmetatable", set_metatable.clone())?;
    debug.set("setrawmetatable", set_metatable)?;

    let is_readonly = marked_function(lua, |lua, table: Table| unsafe {
        lua.exec_raw::<bool>((table,), |state| {
            let slot = mlua::ffi::lua_gettop(state);
            let readonly = mlua::ffi::lua_getreadonly(state, slot) != 0;
            mlua::ffi::lua_remove(state, slot);
            mlua::ffi::lua_pushboolean(state, if readonly { 1 } else { 0 });
        })
    })?;
    globals.set("isreadonly", is_readonly)?;

    let set_readonly = marked_function(lua, |lua, (table, readonly): (Table, bool)| {
        set_table_readonly(lua, table, readonly)
    })?;
    globals.set("setreadonly", set_readonly)?;

    let make_writeable = marked_function(lua, |lua, table: Table| {
        set_table_readonly(lua, table, false)
    })?;
    globals.set("make_writeable", make_writeable.clone())?;
    globals.set("makewriteable", make_writeable)?;

    let make_readonly = marked_function(lua, |lua, table: Table| {
        set_table_readonly(lua, table, true)
    })?;
    globals.set("make_readonly", make_readonly.clone())?;
    globals.set("makereadonly", make_readonly)?;

    // Keep a strong local handle while creating the function table above; this
    // also verifies that the VM registry is genuinely a table at installation.
    let _ = registry;
    install_thread_helpers(lua)?;
    install_stack_helpers(lua, &debug)?;
    install_profiler(lua, &debug)?;
    install_memory_categories(lua, &debug)?;
    install_namecall_query(lua)?;
    install_vm_inspection(lua, &debug)?;
    Ok(())
}

unsafe extern "C-unwind" {
    fn rove_vm_getgc(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int;
    fn rove_vm_getconstants(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int;
    fn rove_vm_getconstant(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int;
    fn rove_vm_setconstant(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int;
    fn rove_vm_functiondata(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int;
    fn rove_vm_getproto(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int;
    fn rove_vm_getprotos(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int;
    fn rove_vm_getstack(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int;
    fn rove_vm_setstack(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int;
}

fn vm_c_function(lua: &Lua, callback: mlua::ffi::lua_CFunction) -> mlua::Result<Function> {
    let function = unsafe {
        lua.exec_raw::<Function>((), |state| {
            mlua::ffi::lua_pushcfunction(state, callback);
        })?
    };
    super::mark_executor_closure(lua, &function)?;
    Ok(function)
}

fn sha384_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    use std::fmt::Write;
    let digest = sha2::Sha384::digest(bytes);
    let mut hex = String::with_capacity(96);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn install_vm_inspection(lua: &Lua, debug: &Table) -> mlua::Result<()> {
    let globals = lua.globals();
    let getgc = vm_c_function(lua, rove_vm_getgc)?;
    globals.set("getgc", getgc.clone())?;
    for (name, callback) in [
        (
            "getconstants",
            rove_vm_getconstants as mlua::ffi::lua_CFunction,
        ),
        (
            "getconstant",
            rove_vm_getconstant as mlua::ffi::lua_CFunction,
        ),
        (
            "setconstant",
            rove_vm_setconstant as mlua::ffi::lua_CFunction,
        ),
        ("getprotos", rove_vm_getprotos as mlua::ffi::lua_CFunction),
        ("getproto", rove_vm_getproto as mlua::ffi::lua_CFunction),
    ] {
        let func = vm_c_function(lua, callback)?;
        debug.set(name, func.clone())?;
        globals.set(name, func)?;
    }
    let getconstants: Function = debug.get("getconstants")?;
    let getupvalues: Function = debug.get("getupvalues")?;
    let functiondata = vm_c_function(lua, rove_vm_functiondata)?;
    let hash_functiondata = functiondata.clone();
    let get_function_hash = marked_function(lua, move |_, function: Function| {
        let data: mlua::LuaString = hash_functiondata.call(function)?;
        Ok(sha384_hex(&data.as_bytes()))
    })?;
    globals.set("getfunctionhash", get_function_hash.clone())?;
    debug.set("getfunctionhash", get_function_hash)?;

    let userdata_eq = lua
        .load("local a, b = ...; return a == b")
        .set_name("=filtergc-userdata-eq")
        .into_function()?;
    super::mark_executor_closure(lua, &userdata_eq)?;

    let weak_getgc = getgc;
    let weak_getconstants = getconstants;
    let weak_getupvalues = getupvalues;
    let weak_functiondata = functiondata;
    let is_executor: Option<Function> = globals.get("isexecutorclosure").ok();
    let filter_gc_fn = marked_function(
        lua,
        move |lua, (kind, options, return_one): (Option<Value>, Option<Value>, Option<Value>)| {
            let Some(Value::String(kind_str)) = kind else {
                return Err(mlua::Error::RuntimeError(
                    "filter type must be function or table".into(),
                ));
            };
            let kind_text = kind_str
                .to_str()
                .map_err(|_| mlua::Error::RuntimeError("filter type must be function or table".into()))?;
            let options_table = match options {
                None | Some(Value::Nil) => None,
                Some(Value::Table(table)) => Some(table),
                Some(_) => {
                    return Err(mlua::Error::RuntimeError(
                        "filter options must be a table".into(),
                    ))
                }
            };
            let return_one = match return_one {
                None | Some(Value::Nil) => false,
                Some(Value::Boolean(flag)) => flag,
                Some(_) => {
                    return Err(mlua::Error::RuntimeError(
                        "return_one must be a boolean".into(),
                    ))
                }
            };
            filter_gc(
                lua,
                &weak_getgc,
                &weak_getconstants,
                &weak_getupvalues,
                &weak_functiondata,
                &userdata_eq,
                is_executor.as_ref(),
                &kind_text,
                options_table,
                return_one,
            )
        },
    )?;
    globals.set("filtergc", filter_gc_fn)?;
    Ok(())
}

fn lua_values_equal(userdata_eq: &Function, left: &Value, right: &Value) -> bool {
    let as_f64 = |v: &Value| match v {
        Value::Integer(i) => Some(*i as f64),
        Value::Number(n) => Some(*n),
        _ => None,
    };
    if let (Some(a), Some(b)) = (as_f64(left), as_f64(right)) {
        if a.is_nan() || b.is_nan() {
            return a.is_nan() && b.is_nan();
        }
        if a == 0.0 && b == 0.0 {
            let left_neg = matches!(left, Value::Number(n) if n.is_sign_negative());
            let right_neg = matches!(right, Value::Number(n) if n.is_sign_negative());
            return left_neg == right_neg;
        }
        return a == b;
    }
    if let (Value::UserData(a), Value::UserData(b)) = (left, right) {
        if a == b {
            return true;
        }
        return userdata_eq
            .call::<bool>((a.clone(), b.clone()))
            .unwrap_or(false);
    }
    left == right
}

fn has_filter_member(userdata_eq: &Function, wanted: &Value, candidates: &Table) -> mlua::Result<bool> {
    for pair in candidates.clone().pairs::<Value, Value>() {
        let (_, value) = pair?;
        if lua_values_equal(userdata_eq, wanted, &value) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn collect_table_values(table: &Table) -> mlua::Result<Vec<Value>> {
    let mut out = Vec::new();
    for pair in table.clone().pairs::<Value, Value>() {
        let (_, value) = pair?;
        out.push(value);
    }
    Ok(out)
}

fn raw_function_env_matches(
    lua: &Lua,
    function: &Function,
    expected: &Table,
) -> mlua::Result<bool> {
    unsafe {
        lua.exec_raw::<bool>((function.clone(), expected.clone()), |state| {
            let expected_slot = mlua::ffi::lua_gettop(state);
            let function_slot = expected_slot - 1;
            mlua::ffi::lua_getfenv(state, function_slot);
            let matches = mlua::ffi::lua_rawequal(state, -1, expected_slot);
            mlua::ffi::lua_settop(state, function_slot - 1);
            mlua::ffi::lua_pushboolean(state, matches);
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn filter_gc(
    lua: &Lua,
    getgc: &Function,
    getconstants: &Function,
    getupvalues: &Function,
    functiondata: &Function,
    userdata_eq: &Function,
    is_executor: Option<&Function>,
    kind: &str,
    options: Option<Table>,
    return_one: bool,
) -> mlua::Result<Value> {
    if !matches!(kind, "function" | "table") {
        return Err(mlua::Error::RuntimeError(
            "filter type must be function or table".into(),
        ));
    }
    if let Some(options) = &options {
        for pair in options.clone().pairs::<Value, Value>() {
            let (key, value) = pair?;
            let key = match key {
                Value::String(key) => key.to_string_lossy(),
                _ => {
                    return Err(mlua::Error::RuntimeError(
                        "filter option names must be strings".into(),
                    ))
                }
            };
            let valid = match key.as_str() {
                "Name" | "Hash" => matches!(value, Value::String(_)),
                "IgnoreExecutor" => matches!(value, Value::Boolean(_)),
                "Constants" | "Upvalues" | "Keys" | "Values" | "KeyValuePairs" | "Metatable"
                | "Environment" => {
                    matches!(value, Value::Table(_))
                }
                _ => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "unknown filter option {key}"
                    )))
                }
            };
            if !valid {
                return Err(mlua::Error::RuntimeError(format!(
                    "invalid filter option {key}"
                )));
            }
        }
    }

    let ignore_executor = match &options {
        Some(opts) => opts.raw_get::<Option<bool>>("IgnoreExecutor")?.unwrap_or(true),
        None => true,
    };
    let expected_name = match &options {
        Some(opts) => opts.raw_get::<Option<String>>("Name")?,
        None => None,
    };
    let expected_hash = match &options {
        Some(opts) => opts.raw_get::<Option<String>>("Hash")?,
        None => None,
    };
    let expected_environment = match &options {
        Some(opts) => opts.raw_get::<Option<Table>>("Environment")?,
        None => None,
    };
    let constants_table = match &options {
        Some(opts) => opts.raw_get::<Option<Table>>("Constants")?,
        None => None,
    };
    let upvalues_table = match &options {
        Some(opts) => opts.raw_get::<Option<Table>>("Upvalues")?,
        None => None,
    };
    let keys_table = match &options {
        Some(opts) => opts.raw_get::<Option<Table>>("Keys")?,
        None => None,
    };
    let values_table = match &options {
        Some(opts) => opts.raw_get::<Option<Table>>("Values")?,
        None => None,
    };
    let pairs_table = match &options {
        Some(opts) => opts.raw_get::<Option<Table>>("KeyValuePairs")?,
        None => None,
    };
    let metatable = match &options {
        Some(opts) => opts.raw_get::<Option<Table>>("Metatable")?,
        None => None,
    };

    let expected_constants = constants_table
        .as_ref()
        .map(collect_table_values)
        .transpose()?;
    let expected_upvalues = upvalues_table
        .as_ref()
        .map(collect_table_values)
        .transpose()?;
    let expected_keys = keys_table.as_ref().map(collect_table_values).transpose()?;
    let expected_values = values_table
        .as_ref()
        .map(collect_table_values)
        .transpose()?;
    let expected_pairs = if let Some(expected) = &pairs_table {
        let mut entries = Vec::new();
        for pair in expected.clone().pairs::<Value, Value>() {
            entries.push(pair?);
        }
        Some(entries)
    } else {
        None
    };

    let all: Table = getgc.call(kind == "table")?;
    let mut excluded_table_ptrs = std::collections::HashSet::new();
    if kind == "table" {
        if let Some(opts) = &options {
            excluded_table_ptrs.insert(opts.to_pointer() as usize);
        }
        for subtable in [&keys_table, &values_table, &pairs_table]
            .into_iter()
            .flatten()
        {
            excluded_table_ptrs.insert(subtable.to_pointer() as usize);
        }
        // Luau stores LBC_CONSTANT_TABLE / LBC_CONSTANT_TABLE_WITH_CONSTANTS
        // template LuaTables inside Proto::k for DUPTABLE literals. Those
        // compiler template tables are bytecode constants, not script tables.
        for pair in all.clone().pairs::<Value, Value>() {
            let (_, candidate) = pair?;
            let Value::Function(function) = candidate else {
                continue;
            };
            if function.info().what == "C" {
                continue;
            }
            if let Ok(constants) = getconstants.call::<Table>(function) {
                for entry in constants.pairs::<Value, Value>() {
                    if let Ok((_, Value::Table(template))) = entry {
                        excluded_table_ptrs.insert(template.to_pointer() as usize);
                    }
                }
            }
        }
    }
    let result = lua.create_table()?;
    let mut count = 0;

    for pair in all.pairs::<Value, Value>() {
        let (_, candidate) = pair?;
        let matches = if kind == "function" {
            let Value::Function(function) = &candidate else {
                continue;
            };
            let info = function.info();
            let is_c_function = info.what == "C";
            let requires_lclosure = expected_constants.is_some()
                || expected_upvalues.is_some()
                || expected_hash.is_some();
            if is_c_function && requires_lclosure {
                false
            } else if expected_name
                .as_ref()
                .is_some_and(|name| info.name.as_deref().unwrap_or("") != name.as_str())
            {
                false
            } else if ignore_executor
                && is_executor.is_some_and(|is_executor| {
                    is_executor.call::<bool>(function.clone()).unwrap_or(false)
                })
            {
                false
            } else {
                let environment_matches = if let Some(expected) = &expected_environment {
                    raw_function_env_matches(lua, function, expected)?
                } else {
                    true
                };
                let upvalues_match = if !environment_matches {
                    false
                } else if let Some(expected) = &expected_upvalues {
                    let actual: Table = getupvalues.call(function.clone())?;
                    let mut matched = true;
                    for wanted in expected {
                        if !has_filter_member(userdata_eq, wanted, &actual)? {
                            matched = false;
                            break;
                        }
                    }
                    matched
                } else {
                    true
                };
                let constants_match = if !upvalues_match {
                    false
                } else if let Some(expected) = &expected_constants {
                    let actual: Table = getconstants.call(function.clone())?;
                    let mut matched = true;
                    for wanted in expected {
                        if !has_filter_member(userdata_eq, wanted, &actual)? {
                            matched = false;
                            break;
                        }
                    }
                    matched
                } else {
                    true
                };
                let hash_matches = if !constants_match {
                    false
                } else if let Some(expected) = &expected_hash {
                    if expected.len() != 96 {
                        false
                    } else {
                        let data: mlua::LuaString = functiondata.call(function.clone())?;
                        let actual = sha384_hex(&data.as_bytes());
                        actual.eq_ignore_ascii_case(expected)
                    }
                } else {
                    true
                };
                upvalues_match && constants_match && hash_matches
            }
        } else {
            let Value::Table(table) = &candidate else {
                continue;
            };
            if excluded_table_ptrs.contains(&(table.to_pointer() as usize)) {
                false
            } else {
                let metatable_matches = if let Some(want) = &metatable {
                    match raw_get_metatable(lua, Value::Table(table.clone()))? {
                        Value::Table(actual) => actual.to_pointer() == want.to_pointer(),
                        _ => false,
                    }
                } else {
                    true
                };
                let keys_match = if !metatable_matches {
                    false
                } else if let Some(expected) = &expected_keys {
                    let mut matched = true;
                    for key in expected {
                        if matches!(table.raw_get::<Value>(key.clone())?, Value::Nil) {
                            matched = false;
                            break;
                        }
                    }
                    matched
                } else {
                    true
                };
                let pairs_match = if !keys_match {
                    false
                } else if let Some(expected) = &expected_pairs {
                    let mut matched = true;
                    for (key, wanted) in expected {
                        let actual: Value = table.raw_get(key.clone())?;
                        if !lua_values_equal(userdata_eq, wanted, &actual) {
                            matched = false;
                            break;
                        }
                    }
                    matched
                } else {
                    true
                };
                let values_match = if !pairs_match {
                    false
                } else if let Some(expected) = &expected_values {
                    let mut matched = true;
                    for wanted in expected {
                        if !has_filter_member(userdata_eq, wanted, table)? {
                            matched = false;
                            break;
                        }
                    }
                    matched
                } else {
                    true
                };
                metatable_matches && keys_match && pairs_match && values_match
            }
        };
        if matches {
            if return_one {
                return Ok(candidate);
            }
            count += 1;
            result.raw_set(count, candidate)?;
        }
    }
    if return_one {
        Ok(Value::Nil)
    } else {
        Ok(Value::Table(result))
    }
}

pub fn stack_function(lua: &Lua, level: i32) -> mlua::Result<Option<(Function, i32)>> {
    stack_function_in_thread(lua, None, level)
}

#[cfg(test)]
mod vm_inspection_tests {
    use super::*;

    #[test]
    fn gc_enumeration_returns_real_live_functions_tables_and_userdata_classes() {
        let lua = Lua::new();
        super::super::install(&lua).unwrap();
        lua.load(
            r#"
            local function visible_function() return 'live function marker' end
            local visible_table = { marker = 'live table marker' }
            _G.__inspection_function = visible_function
            _G.__inspection_table = visible_table
            local functions = getgc()
            local all = getgc(true)
            local found_function, found_table = false, false
            for _, value in functions do
                if value == visible_function then found_function = true end
            end
            for _, value in all do
                if value == visible_function then found_function = true end
                if value == visible_table then found_table = true end
            end
            assert(found_function and found_table)
            assert(#all >= #functions)
            _G.__inspection_function = nil
            _G.__inspection_table = nil
        "#,
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn getgc_true_collects_stale_heap_before_snapshot_under_memory_limit() {
        let lua = Lua::new();
        super::super::install(&lua).unwrap();
        let churn = lua
            .load(
                r#"
            local retained = { marker = "must remain discoverable" }
            _G.__inspection_retained = retained
            local weak = setmetatable({}, { __mode = "v" })
            _G.__inspection_weak = weak
            do
                for i = 1, 100000 do
                    local transient = { index = i, text = tostring(i), a = i, b = i }
                    if i == 100000 then weak[1] = transient end
                end
            end
        "#,
        )
            .into_function()
            .unwrap();
        let repeated_scans = lua
            .load(
                r#"
            local retained = _G.__inspection_retained
            local weak = _G.__inspection_weak
            local snapshot = getgc(true)
            assert(weak[1] == nil, "getgc should sweep unreachable heap objects first")
            local found = false
            for _, object in snapshot do
                if object == retained then found = true; break end
            end
            assert(found)
            snapshot = nil
            for _ = 1, 24 do
                local next_snapshot = getgc(true)
                local still_found = false
                for _, object in next_snapshot do
                    if object == retained then still_found = true; break end
                end
                assert(still_found)
                next_snapshot = nil
            end
            _G.__inspection_retained = nil
            _G.__inspection_weak = nil
        "#,
            )
            .into_function()
            .unwrap();

        // Suppress collection only while constructing the stale heap, then
        // restart it immediately before the constrained getgc call.
        unsafe {
            lua.exec_raw::<()>((), |state| {
                mlua::ffi::lua_gc(state, mlua::ffi::LUA_GCSTOP, 0);
            })
            .unwrap();
        }
        churn.call::<()>(()).unwrap();
        unsafe {
            lua.exec_raw::<()>((), |state| {
                mlua::ffi::lua_gc(state, mlua::ffi::LUA_GCRESTART, 0);
            })
            .unwrap();
        }

        // Keep the amount cap below the deliberately accumulated stale heap.
        // getgc must sweep that garbage before allocating its live snapshot.
        lua.set_memory_limit(8 * 1024 * 1024).unwrap();
        repeated_scans
            .call::<()>(())
        .expect("getgc(true) should exclude unreachable garbage and survive repeated bounded scans");
        assert!(lua.gc_is_running(), "getgc should leave automatic collection enabled");
    }

    #[test]
    fn active_proto_inspection_does_not_collect_existing_unreferenced_closures() {
        let lua = Lua::new();
        super::super::install(&lua).unwrap();
        let fixture: mlua::Function = lua.load(r#"
            return function()
                local result = 0
                local function parent()
                    local function child(value) result = value; return result end
                end
                parent()
                local active = debug.getproto(parent, 1, true)
                assert(#active == 1, 'inspection collected the existing child closure')
                assert(active[1](71) == 71 and result == 71)
            end
        "#).eval().unwrap();
        lua.gc_collect().unwrap();
        fixture.call::<()>(()).unwrap();
        assert!(lua.gc_is_running());
    }

    #[test]
    fn constants_and_child_prototypes_are_read_from_live_luau_closures() {
        let lua = Lua::new();
        super::super::install(&lua).unwrap();
        lua.load(
            r#"
            local function parent()
                local function child() return 'child literal', 73 end
                return child
            end
            local constants = debug.getconstants(parent)
            local found = false
            for _, value in constants do
                if value == 'parent literal' then found = true end
            end
            -- Keep a guaranteed parent-proto literal in this function's code.
            local with_literal = function() return 'parent literal' end
            constants = debug.getconstants(with_literal)
            found = false
            for _, value in constants do if value == 'parent literal' then found = true end end
            assert(found)
            local protos = debug.getprotos(parent)
            assert(#protos == 1 and type(protos[1]) == 'function')
            local active = debug.getproto(parent, 1, true)
            assert(type(active) == 'table')
            assert(not pcall(protos[1]))
            assert(not pcall(debug.getconstant, print, 1))
            assert(not pcall(debug.getconstant, with_literal, 100000))
        "#,
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn function_hash_and_filtergc_match_real_functions_and_tables() {
        let lua = Lua::new();
        super::super::install(&lua).unwrap();
        lua.load(
            r#"
            local target = function() return 'filter literal', 91 end
            local other = function() return 'different literal', 92 end
            local target_hash = getfunctionhash(target)
            assert(#target_hash == 96 and target_hash:match('^[0-9a-f]+$'))
            assert(target_hash == getfunctionhash(target))
            assert(target_hash ~= getfunctionhash(other))
            local by_constant = filtergc('function', {Constants={'filter literal'}})
            local found = false
            for _, value in by_constant do if value == target then found = true end end
            assert(found)
            local by_hash = filtergc('function', {Hash=target_hash}, true)
            assert(type(by_hash) == 'function' and getfunctionhash(by_hash) == target_hash)
            assert(filtergc('function', {Name='no such closure'}, true) == nil)
            local wanted = { alpha = 17, beta = 'needle' }
            local tables = filtergc('table', {
                Keys={'alpha'}, Values={'needle'}, KeyValuePairs={alpha=17},
                Metatable=getmetatable(wanted)
            })
            found = false
            for _, value in tables do if value == wanted then found = true end end
            local by_key = filtergc('table', {KeyValuePairs={alpha=17}})
            for _, value in by_key do if value == wanted then found = true end end
            assert(found)
            assert(not pcall(filtergc, 'userdata', {}))
            assert(not pcall(filtergc, 'table', {Unknown=true}))
        "#,
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn filtergc_matches_a_negative_zero_bytecode_constant() {
        let lua = Lua::new();
        super::super::install(&lua).unwrap();
        lua.load(
            r#"
            local function negative_zero() return -0 end
            _G.__negative_zero_fixture = negative_zero
            local found_constant = false
            for _, value in debug.getconstants(negative_zero) do
                if type(value) == 'number' and value == 0 and 1 / value == -math.huge then
                    found_constant = true
                end
            end
            assert(found_constant, 'the compiled literal must preserve negative zero')

            local matches = filtergc('function', {Constants={-0}})
            local found_function = false
            for _, candidate in matches do
                if candidate == negative_zero then found_function = true end
            end
            assert(found_function, 'filtergc should find a closure with a -0 constant')
            _G.__negative_zero_fixture = nil
        "#,
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn setconstant_changes_matching_primitive_and_rejects_invalid_or_import_slots() {
        let lua = Lua::new();
        super::super::install(&lua).unwrap();
        lua.load(
            r#"
            local function target() return 'before', 37 end
            local constants = debug.getconstants(target)
            local string_index
            for index, value in constants do
                if value == 'before' then string_index = index end
            end
            assert(string_index)
            assert(debug.setconstant(target, string_index, 'after') == nil)
            assert(target() == 'after')
            assert(not pcall(debug.setconstant, target, string_index, 99))
            assert(target() == 'after')
            assert(not pcall(debug.setconstant, target, 100000, 'bad'))
            assert(not pcall(debug.setconstant, print, 1, 'bad'))

            local function imported() return math.abs(-5), 'imported marker' end
            debug.getconstants(imported)
            for index = 1, 64 do
                -- This function contains no boolean literals. A bool write to
                -- its imported-function cache or any other constant must fail.
                local ok = pcall(debug.setconstant, imported, index, true)
                assert(not ok)
            end
            local number, marker = imported()
            assert(number == 5 and marker == 'imported marker')
        "#,
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn filtergc_function_environment_matches_raw_env_without_invoking_metatables() {
        let lua = Lua::new();
        super::super::install(&lua).unwrap();
        lua.load(
            r#"
            local hostile_mt = {
                __eq = function() error("hostile __eq invoked") end,
                __index = function() error("hostile __index invoked") end,
            }
            local env_a = setmetatable({}, hostile_mt)
            local env_b = setmetatable({}, hostile_mt)
            local fn_a = setfenv(function() return "a" end, env_a)
            local fn_b = setfenv(function() return "b" end, env_b)
            local exec_c = newcclosure(fn_a)
            _G.__env_keep = { fn_a, fn_b, exec_c }

            local default_hits = filtergc("function", setmetatable({ Environment = env_a }, hostile_mt))
            local saw_a, saw_b, saw_exec = false, false, false
            for _, candidate in ipairs(default_hits) do
                if candidate == fn_a then saw_a = true end
                if candidate == fn_b then saw_b = true end
                if candidate == exec_c then saw_exec = true end
            end
            assert(saw_a and not saw_b and not saw_exec)

            local one_hit = filtergc("function", { Environment = env_a, Constants = { "a" } }, true)
            assert(one_hit == fn_a)

            local all_hits = filtergc("function", { Environment = env_a, IgnoreExecutor = false })
            local saw_a_all, saw_b_all, saw_exec_all = false, false, false
            for _, candidate in ipairs(all_hits) do
                if candidate == fn_a then saw_a_all = true end
                if candidate == fn_b then saw_b_all = true end
                if candidate == exec_c then saw_exec_all = true end
            end
            assert(saw_a_all and not saw_b_all and saw_exec_all)

            assert(not pcall(filtergc, "function", { Environment = "not-a-table" }))
            assert(not pcall(filtergc, "function", { Environment = 123 }))
            assert(not pcall(filtergc, "function", { Environment = false }))
            assert(not pcall(filtergc, "function", { Environment = newproxy(true) }))
            assert(not pcall(filtergc, "function", { Environment = function() end }))
            _G.__env_keep = nil
        "#,
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn filtergc_function_skips_table_gc_scan() {
        let lua = Lua::new();
        super::super::install(&lua).unwrap();
        lua.load(
            r#"
            local calls = {}
            local old_getgc
            old_getgc = hookfunction(getgc, function(include_tables)
                table.insert(calls, include_tables)
                return old_getgc(include_tables)
            end)
            filtergc("function", {})
            filtergc("table", {})
            restorefunction(getgc)
            assert(#calls == 2)
            assert(calls[1] == false, "function filtergc must pass false to getgc")
            assert(calls[2] == true, "table filtergc must pass true to getgc")
        "#,
        )
        .exec()
        .unwrap();
    }
}

fn stack_function_in_thread(
    lua: &Lua,
    thread: Option<Thread>,
    level: i32,
) -> mlua::Result<Option<(Function, i32)>> {
    unsafe {
        lua.exec_raw((thread,), |state| {
            let thread_slot = mlua::ffi::lua_gettop(state);
            let target = mlua::ffi::lua_tothread(state, thread_slot);
            let same_thread = target.is_null() || target == state;
            let target = if same_thread { state } else { target };
            let mut info: mlua::ffi::lua_Debug = std::mem::zeroed();
            if mlua::ffi::lua_getinfo(
                target,
                if same_thread {
                    level.saturating_add(1)
                } else {
                    level
                },
                c"slnuaf".as_ptr(),
                &mut info,
            ) == 0
            {
                mlua::ffi::lua_pushnil(state);
                mlua::ffi::lua_pushinteger_(state, -1);
            } else {
                if !same_thread {
                    mlua::ffi::lua_xmove(target, state, 1);
                }
                mlua::ffi::lua_pushinteger_(state, info.currentline);
            }
            mlua::ffi::lua_remove(state, thread_slot);
        })
        .map(|(function, line): (Option<Function>, i32)| function.map(|f| (f, line)))
    }
}

pub fn stack_environment(lua: &Lua, level: i32) -> mlua::Result<Option<Table>> {
    unsafe {
        lua.exec_raw((), |state| {
            if level == 0 {
                mlua::ffi::lua_pushthread(state);
                let thread_slot = mlua::ffi::lua_gettop(state);
                mlua::ffi::lua_getfenv(state, thread_slot);
                mlua::ffi::lua_remove(state, thread_slot);
            } else {
                let mut info: mlua::ffi::lua_Debug = std::mem::zeroed();
                if mlua::ffi::lua_getinfo(state, level.saturating_add(1), c"f".as_ptr(), &mut info)
                    == 0
                {
                    mlua::ffi::lua_pushnil(state);
                } else {
                    let function_slot = mlua::ffi::lua_gettop(state);
                    mlua::ffi::lua_getfenv(state, function_slot);
                    mlua::ffi::lua_remove(state, function_slot);
                }
            }
        })
    }
}

unsafe extern "C-unwind" {
    fn rove_vm_deoptimize_safe_environments(state: *mut mlua::ffi::lua_State);
    fn rove_vm_getmemcat(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int;
    fn rove_vm_set_thread_safeenv(
        state: *mut mlua::ffi::lua_State,
        enabled: std::ffi::c_int,
    ) -> std::ffi::c_int;
}

const SAFE_ENVIRONMENTS: &str = "Rove.SafeEnvironments";

/// Roblox runs each script in a Luau safe environment (sandboxed, not shared
/// with other scripts): builtins called through GETIMPORT/FASTCALL take the
/// fastcall path (no call frame) and pcall of a function is a fast protected
/// call, until getfenv/setfenv deoptimizes it. The environment is remembered
/// (weakly) so that an executor hook of a builtin can deoptimize it again.
pub fn mark_environment_safe(lua: &Lua, environment: Table) -> mlua::Result<()> {
    let registered = match lua.named_registry_value::<Option<Table>>(SAFE_ENVIRONMENTS)? {
        Some(table) => table,
        None => {
            let table = lua.create_table()?;
            let weak_keys = lua.create_table()?;
            weak_keys.set("__mode", "k")?;
            table.set_metatable(Some(weak_keys))?;
            lua.set_named_registry_value(SAFE_ENVIRONMENTS, table.clone())?;
            table
        }
    };
    registered.raw_set(environment.clone(), true)?;
    unsafe {
        lua.exec_raw::<()>((environment,), |state| {
            let slot = mlua::ffi::lua_gettop(state);
            mlua::ffi::lua_setsafeenv(state, slot, 1);
            mlua::ffi::lua_remove(state, slot);
        })
    }
}

/// Deoptimize every safe script environment, so builtin calls in scripts go
/// through the (possibly replaced) library functions again.
pub fn deoptimize_safe_environments(lua: &Lua) -> mlua::Result<()> {
    unsafe {
        lua.exec_raw::<()>((), |state| {
            rove_vm_deoptimize_safe_environments(state);
        })
    }
}

/// Run a chunk load with the running thread's globals marked unsafe, so Luau
/// does not resolve imports at load time. Script threads use their safe
/// environment as globals, and a load from such a thread (require, loadstring,
/// getscriptclosure) must not cache that thread's globals in another chunk.
pub fn without_load_time_imports<R>(
    lua: &Lua,
    load: impl FnOnce() -> mlua::Result<R>,
) -> mlua::Result<R> {
    let previous = unsafe {
        lua.exec_raw::<bool>((), |state| {
            let previous = rove_vm_set_thread_safeenv(state, 0);
            mlua::ffi::lua_pushboolean(state, previous);
        })?
    };
    let result = load();
    if previous {
        unsafe {
            lua.exec_raw::<()>((), |state| {
                rove_vm_set_thread_safeenv(state, 1);
            })?;
        }
    }
    result
}

pub fn mark_environment_unsafe(lua: &Lua, environment: Table) -> mlua::Result<()> {
    unsafe {
        lua.exec_raw::<()>((environment,), |state| {
            let slot = mlua::ffi::lua_gettop(state);
            mlua::ffi::lua_setsafeenv(state, slot, 0);
            mlua::ffi::lua_remove(state, slot);
        })
    }
}

pub fn set_stack_environment(lua: &Lua, level: i32, environment: Table) -> mlua::Result<bool> {
    unsafe {
        lua.exec_raw((environment,), |state| {
            let environment_slot = mlua::ffi::lua_gettop(state);
            mlua::ffi::lua_setsafeenv(state, environment_slot, 0);
            let target_slot = if level == 0 {
                mlua::ffi::lua_pushthread(state);
                mlua::ffi::lua_gettop(state)
            } else {
                let mut info: mlua::ffi::lua_Debug = std::mem::zeroed();
                if mlua::ffi::lua_getinfo(state, level.saturating_add(1), c"f".as_ptr(), &mut info)
                    == 0
                {
                    0
                } else {
                    mlua::ffi::lua_gettop(state)
                }
            };
            let changed = if target_slot == 0 {
                false
            } else {
                mlua::ffi::lua_pushvalue(state, environment_slot);
                mlua::ffi::lua_setfenv(state, target_slot) != 0
            };
            mlua::ffi::lua_settop(state, environment_slot - 1);
            mlua::ffi::lua_pushboolean(state, if changed { 1 } else { 0 });
        })
    }
}

pub fn upvalues(lua: &Lua, function: Function) -> mlua::Result<Table> {
    unsafe {
        lua.exec_raw((function,), |state| {
            let function_slot = mlua::ffi::lua_gettop(state);
            mlua::ffi::lua_createtable(state, 0, 0);
            let table_slot = mlua::ffi::lua_gettop(state);
            let mut index = 1;
            while !mlua::ffi::lua_getupvalue(state, function_slot, index).is_null() {
                mlua::ffi::lua_rawseti_(state, table_slot, index);
                index += 1;
            }
            mlua::ffi::lua_remove(state, function_slot);
        })
    }
}

fn current_thread(lua: &Lua) -> mlua::Result<Thread> {
    unsafe {
        lua.exec_raw::<Thread>((), |state| {
            mlua::ffi::lua_pushthread(state);
        })
    }
}

fn thread_environment(lua: &Lua, thread: Thread) -> mlua::Result<Table> {
    unsafe {
        lua.exec_raw((thread,), |state| {
            let thread_slot = mlua::ffi::lua_gettop(state);
            mlua::ffi::lua_getfenv(state, thread_slot);
            mlua::ffi::lua_remove(state, thread_slot);
        })
    }
}

fn thread_script(lua: &Lua, thread: Thread) -> mlua::Result<Value> {
    unsafe {
        lua.exec_raw((thread,), |state| {
            let thread_slot = mlua::ffi::lua_gettop(state);
            mlua::ffi::lua_getfenv(state, thread_slot);
            let env_slot = mlua::ffi::lua_gettop(state);
            mlua::ffi::lua_rawgetfield(state, env_slot, c"script".as_ptr());
            mlua::ffi::lua_remove(state, env_slot);
            mlua::ffi::lua_remove(state, thread_slot);
        })
    }
}

fn all_threads(lua: &Lua) -> mlua::Result<Table> {
    unsafe {
        lua.exec_raw((), |state| {
            let base = mlua::ffi::lua_gettop(state);
            mlua::ffi::lua_createtable(state, 0, 0);
            let output = base + 1;
            mlua::ffi::lua_pushnil(state);
            let mut index = 0;
            while mlua::ffi::lua_next(state, mlua::ffi::LUA_REGISTRYINDEX) != 0 {
                if mlua::ffi::lua_type(state, -1) == mlua::ffi::LUA_TTHREAD
                    && mlua::ffi::lua_tothread(state, -1) != state
                {
                    mlua::ffi::lua_pushvalue(state, -1);
                    index += 1;
                    mlua::ffi::lua_rawseti_(state, output, index);
                }
                mlua::ffi::lua_settop(state, mlua::ffi::lua_gettop(state) - 1);
            }
        })
    }
}

fn install_thread_helpers(lua: &Lua) -> mlua::Result<()> {
    let globals = lua.globals();
    globals.set(
        "getcurrentthread",
        marked_function(lua, |lua, ()| current_thread(lua))?,
    )?;
    let all = marked_function(lua, |lua, ()| all_threads(lua))?;
    globals.set("getallthreads", all.clone())?;
    globals.set("getthreads", all)?;
    let environment = marked_function(lua, |lua, thread: Thread| thread_environment(lua, thread))?;
    globals.set("gettenv", environment.clone())?;
    globals.set("getthreadenv", environment)?;
    let script = marked_function(lua, |lua, thread: Thread| thread_script(lua, thread))?;
    globals.set("getscriptfromthread", script)?;
    let calling_script =
        marked_function(lua, |lua, ()| thread_script(lua, current_thread(lua)?))?;
    globals.set("getcallingscript", calling_script.clone())?;
    globals.set("getcaller", calling_script)?;
    Ok(())
}

fn profile_record(lua: &Lua, thread: Thread, create: bool) -> mlua::Result<Option<AnyUserData>> {
    let store = lua
        .app_data_ref::<ProfileStore>()
        .ok_or_else(|| mlua::Error::RuntimeError("profiler state is not installed".into()))?
        .0
        .clone();
    if let Some(record) = store.get::<Option<AnyUserData>>(thread.clone())? {
        return Ok(Some(record));
    }
    if !create {
        return Ok(None);
    }
    let record = lua.create_userdata(ProfileData::default())?;
    store.set(thread, record.clone())?;
    Ok(Some(record))
}

fn install_profiler(lua: &Lua, debug: &Table) -> mlua::Result<()> {
    let store = lua.create_table()?;
    let weak_keys = lua.create_table()?;
    weak_keys.set("__mode", "k")?;
    store.set_metatable(Some(weak_keys))?;
    lua.set_app_data(ProfileStore(store));

    debug.set(
        "profilebegin",
        lua.create_function(|lua, args: mlua::MultiValue| {
            // Roblox (checked): no argument or nil is its own message, other
            // non-strings are the usual Luau argument error (numbers coerce);
            // long labels and deep nesting are accepted.
            let label = match args.front() {
                None | Some(Value::Nil) => {
                    return Err(mlua::Error::RuntimeError(
                        "debug.profilebegin(string) parameter must be string, got an unexpected type. Not opening profile block.".into(),
                    ))
                }
                Some(value @ (Value::String(_) | Value::Integer(_) | Value::Number(_))) => lua
                    .coerce_string(value.clone())?
                    .map(|label| label.to_string_lossy())
                    .unwrap_or_default(),
                Some(other) => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "invalid argument #1 to 'profilebegin' (string expected, got {})",
                        super::super::world::luau_typeof(lua, other)
                    )))
                }
            };
            let label = if label.len() > PROFILE_MAX_LABEL_BYTES {
                label.chars().scan(0, |size, c| {
                    *size += c.len_utf8();
                    (*size <= PROFILE_MAX_LABEL_BYTES).then_some(c)
                }).collect()
            } else {
                label
            };
            let thread = current_thread(lua)?;
            let record = profile_record(lua, thread, true)?.ok_or_else(|| {
                mlua::Error::RuntimeError("could not create profiler record".into())
            })?;
            let mut data = record.borrow_mut::<ProfileData>()?;
            if data.stack.len() >= PROFILE_MAX_DEPTH {
                // Keep the local record bounded; Roblox accepts deeper nesting.
                return Ok(());
            }
            if !data.by_label.contains_key(&label) && data.by_label.len() < PROFILE_MAX_LABELS {
                data.by_label.insert(label.clone(), (0, 0.0));
            }
            data.stack.push(ProfileSpan {
                label,
                started: Instant::now(),
            });
            Ok(())
        })?,
    )?;
    debug.set(
        "profileend",
        lua.create_function(|lua, _: mlua::MultiValue| {
            // Roblox only logs "No active profile annotation" for an
            // unmatched profileend; the call itself succeeds.
            let thread = current_thread(lua)?;
            let Some(record) = profile_record(lua, thread, false)? else {
                return Ok(());
            };
            let mut data = record.borrow_mut::<ProfileData>()?;
            let Some(span) = data.stack.pop() else {
                return Ok(());
            };
            let elapsed = span.started.elapsed().as_secs_f64();
            data.completed = data.completed.saturating_add(1);
            data.elapsed_seconds += elapsed;
            if let Some(stats) = data.by_label.get_mut(&span.label) {
                stats.0 = stats.0.saturating_add(1);
                stats.1 += elapsed;
            } else {
                data.overflow_completed = data.overflow_completed.saturating_add(1);
                data.overflow_elapsed_seconds += elapsed;
            }
            Ok(())
        })?,
    )?;
    Ok(())
}

pub fn profiler_report(lua: &Lua, thread: &Thread) -> mlua::Result<Option<ProfilerReport>> {
    let Some(record) = profile_record(lua, thread.clone(), false)? else {
        return Ok(None);
    };
    let data = record.borrow::<ProfileData>()?;
    Ok(Some(ProfilerReport {
        completed: data.completed,
        elapsed_seconds: data.elapsed_seconds,
        by_label: data.by_label.clone(),
        overflow_completed: data.overflow_completed,
        overflow_elapsed_seconds: data.overflow_elapsed_seconds,
    }))
}

fn install_memory_categories(lua: &Lua, debug: &Table) -> mlua::Result<()> {
    // Roblox (checked): the category name belongs to the thread and new
    // threads start with their creator's; before any set it is "=" plus the
    // script's chunk name. setmemorycategory returns the previous name and
    // accepts any string (numbers coerce), resetmemorycategory leaves the
    // name unchanged. The VM memory category carries the inheritance: Luau
    // gives a new thread its creator's active category.
    let names_by_category = Rc::new(RefCell::new(Vec::<String>::new()));
    let thread_names = lua.create_table()?;
    let weak_keys = lua.create_table()?;
    weak_keys.set("__mode", "k")?;
    thread_names.set_metatable(Some(weak_keys))?;
    fn default_category(lua: &Lua) -> String {
        // The innermost Luau function on the stack (pcall and other C callers
        // are skipped).
        let mut level = 1;
        loop {
            let found = lua.inspect_stack(level, |d| {
                let source = d.source();
                (source.what != "C").then(|| source.short_src.map(|s| s.to_string()).unwrap_or_default())
            });
            match found {
                None => return "=".into(),
                Some(Some(source)) => return format!("={source}"),
                Some(None) => level += 1,
            }
        }
    }
    let current = {
        let names_by_category = names_by_category.clone();
        let thread_names = thread_names.clone();
        move |lua: &Lua| -> mlua::Result<String> {
            let thread = current_thread(lua)?;
            if let Some(name) = thread_names.raw_get::<Option<String>>(thread)? {
                return Ok(name);
            }
            let category = unsafe {
                lua.exec_raw::<i64>((), |state| {
                    mlua::ffi::lua_pushinteger(state, rove_vm_getmemcat(state) as _);
                })?
            };
            Ok(usize::try_from(category - 1)
                .ok()
                .and_then(|index| names_by_category.borrow().get(index).cloned())
                .unwrap_or_else(|| default_category(lua)))
        }
    };
    let get_current = current.clone();
    debug.set(
        "getmemorycategory",
        lua.create_function(move |lua, _: mlua::MultiValue| get_current(lua))?,
    )?;
    for (name, message) in [
        ("dumpheap", "debug.dumpheap is not enabled."),
        ("dumprefs", "debug.dumprefs is not enabled."),
        ("tracerefs", "debug.tracerefs is not enabled."),
        ("loadmodule", "debug.loadmodule is not enabled."),
        ("dumpcodesize", "dumpcodesize can only be called from CommandBar"),
    ] {
        debug.set(
            name,
            lua.create_function(move |_, _: mlua::MultiValue| -> mlua::Result<()> {
                Err(mlua::Error::RuntimeError(message.into()))
            })?,
        )?;
    }
    debug.set(
        "setmemorycategory",
        lua.create_function(move |lua, name: mlua::LuaString| {
            let name = name.to_string_lossy();
            let previous = current(lua)?;
            let category = {
                let mut names = names_by_category.borrow_mut();
                match names.iter().position(|known| *known == name) {
                    Some(index) => index + 1,
                    None if names.len() + 1 < LUA_MEMORY_CATEGORIES as usize => {
                        names.push(name.clone());
                        names.len()
                    }
                    // Out of VM categories: the name is still reported.
                    None => 0,
                }
            };
            thread_names.raw_set(current_thread(lua)?, name)?;
            unsafe {
                lua.exec_raw::<()>((), |state| {
                    mlua::ffi::lua_setmemcat(state, category as i32);
                })?;
            }
            Ok(previous)
        })?,
    )?;
    debug.set(
        "resetmemorycategory",
        lua.create_function(|lua, _: mlua::MultiValue| unsafe {
            lua.exec_raw::<()>((), |state| {
                mlua::ffi::lua_setmemcat(state, 0);
            })
        })?,
    )?;
    Ok(())
}

fn install_namecall_query(lua: &Lua) -> mlua::Result<()> {
    let globals = lua.globals();
    let get_namecall = if let Some(existing) = globals.get::<Option<Function>>("getnamecallmethod")? {
        super::mark_executor_closure(lua, &existing)?;
        existing
    } else {
        marked_function(lua, |lua, ()| unsafe {
            lua.exec_raw::<Value>((), |state| {
                let atom = mlua::ffi::lua_namecallatom(state, std::ptr::null_mut());
                if atom.is_null() {
                    mlua::ffi::lua_pushnil(state);
                } else {
                    mlua::ffi::lua_pushstring_(state, atom);
                }
            })
        })?
    };
    for alias in [
        "getnamecallmethod",
        "get_namecall_method",
        "get_namecall",
        "getnamecall",
    ] {
        globals.set(alias, get_namecall.clone())?;
    }

    let set_namecall = if let Some(existing) = globals.get::<Option<Function>>("setnamecallmethod")? {
        super::mark_executor_closure(lua, &existing)?;
        existing
    } else {
        marked_function(lua, |_, _: Value| -> mlua::Result<()> {
            Err(mlua::Error::RuntimeError(
                "setnamecallmethod requires the VM closure bindings".into(),
            ))
        })?
    };
    for alias in ["setnamecallmethod", "set_namecall_method"] {
        globals.set(alias, set_namecall.clone())?;
    }
    Ok(())
}

fn stack_level(value: Value) -> mlua::Result<i32> {
    let number = match value {
        Value::Integer(value) => {
            return i32::try_from(value).map_err(|_| {
                mlua::Error::RuntimeError("debug index or level out of range".into())
            });
        }
        Value::Number(value) => value,
        _ => return Err(mlua::Error::RuntimeError("integer level expected".into())),
    };
    if !number.is_finite()
        || number.fract() != 0.0
        || number < i32::MIN as f64
        || number > i32::MAX as f64
    {
        return Err(mlua::Error::RuntimeError(
            "debug index or level out of range".into(),
        ));
    }
    Ok(number as i32)
}

fn install_stack_helpers(lua: &Lua, debug: &Table) -> mlua::Result<()> {
    let globals = lua.globals();
    let valid = marked_function(lua, |lua, value: Value| {
        let level = stack_level(value)?;
        if level < 0 {
            return Ok(false);
        }
        Ok(stack_function(lua, level)?.is_some())
    })?;
    globals.set("validlevel", valid.clone())?;
    globals.set("isvalidlevel", valid.clone())?;
    debug.set("validlevel", valid.clone())?;
    debug.set("isvalidlevel", valid)?;
    let get_callstack = marked_function(lua, |lua, args: Variadic<Value>| {
        let (thread, start) = match args.first() {
            Some(Value::Thread(thread)) => {
                let level = args
                    .get(1)
                    .filter(|v| !matches!(v, Value::Nil))
                    .cloned()
                    .map(stack_level)
                    .transpose()?
                    .unwrap_or(1);
                (Some(thread.clone()), level)
            }
            Some(Value::Nil) | None => (None, 0),
            Some(value) => (None, stack_level(value.clone())?),
        };
        if start < 0 {
            return Err(mlua::Error::RuntimeError(
                "stack level must be nonnegative".into(),
            ));
        }
        let output = lua.create_table()?;
        for offset in 0..PROFILE_MAX_DEPTH {
            let Some(level) = start.checked_add(offset as i32) else {
                break;
            };
            let Some((function, line)) = stack_function_in_thread(lua, thread.clone(), level)?
            else {
                break;
            };
            let function_info = function.info();
            let row = lua.create_table()?;
            row.set("func", function)?;
            row.set(
                "name",
                function_info.name.unwrap_or_else(|| "anonymous".into()),
            )?;
            row.set(
                "source",
                function_info.short_src.unwrap_or_else(|| "?".into()),
            )?;
            row.set("line", line)?;
            output.set(offset + 1, row)?;
        }
        Ok(output)
    })?;
    globals.set("getcallstack", get_callstack.clone())?;
    debug.set("getcallstack", get_callstack)?;

    let get_stack = vm_c_function(lua, rove_vm_getstack)?;
    debug.set("getstack", get_stack.clone())?;
    globals.set("getstack", get_stack)?;
    let set_stack = vm_c_function(lua, rove_vm_setstack)?;
    debug.set("setstack", set_stack.clone())?;
    debug.set("setcallstack", set_stack.clone())?;
    globals.set("setstack", set_stack)?;
    Ok(())
}
