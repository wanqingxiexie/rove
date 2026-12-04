//! Local interaction bindings and the existing bounded host-effect contract.
//! Received interactions still go through the client's schema/ownership checks.
use super::{
    signals,
    world::{self, WorldRef},
};
use mlua::{Lua, MultiValue, Result, Value};
use serde_json::{json, Value as Json};
use std::{collections::HashSet, rc::Rc};

fn error(message: &str) -> mlua::Error {
    mlua::Error::RuntimeError(message.into())
}

fn node(ctx: &WorldRef, value: &Value, class: &str) -> Result<(String, bool)> {
    if !world::instance_belongs_to(value, ctx) {
        return Err(error("interaction requires an Instance in this world"));
    }
    let id = world::instance_id(value).ok_or_else(|| error("interaction requires an Instance"))?;
    if !world::is_a(ctx, &id, class) {
        return Err(error("interaction has the wrong Instance class"));
    }
    let owned = ctx
        .borrow()
        .nodes
        .get(&id)
        .filter(|n| !n.destroyed)
        .map(|n| n.server_owned)
        .ok_or_else(|| error("interaction requires a live Instance"))?;
    Ok((id, owned))
}

fn player(lua: &Lua, ctx: &WorldRef) -> Result<(Value, Json)> {
    let id = ctx.borrow().snapshot["local_player"]
        .as_str()
        .map(str::to_owned);
    match id.filter(|id| world::is_a(ctx, id, "Player")) {
        Some(id) => Ok((world::instance(lua, ctx, &id)?, json!({"$ref":id}))),
        None => Ok((Value::Nil, Json::Null)),
    }
}

fn enqueue(ctx: &WorldRef, row: Json) -> Result<()> {
    let size = row.to_string().len();
    let world = ctx.borrow();
    let rows = world
        .effects
        .get("remote_server_events")
        .and_then(Json::as_array);
    let count = rows.map_or(0, Vec::len);
    let bytes = rows.map_or(0, |rows| {
        rows.iter().map(|row| row.to_string().len()).sum::<usize>()
    });
    if count >= 64 || size > 128 * 1024 || bytes.saturating_add(size) > 256 * 1024 {
        return Err(error("interaction queue limit exceeded"));
    }
    drop(world);
    world::emit(ctx, "remote_server_events", row);
    Ok(())
}

fn reflected(ctx: &WorldRef, id: &str, event: &str, mut args: Vec<Json>) -> Result<()> {
    let signature = {
        let world = ctx.borrow();
        let mut class = world
            .nodes
            .get(id)
            .ok_or_else(|| error("interaction Instance unavailable"))?
            .class_name
            .as_str();
        let mut seen = HashSet::new();
        let mut result = None;
        while seen.insert(class) {
            if let Some(types) = world.snapshot["class_event_signatures"][class][event].as_array() {
                result = Some(types.clone());
                break;
            }
            let Some(parent) = world.snapshot["class_parents"][class].as_str() else {
                break;
            };
            class = parent;
        }
        result.ok_or_else(|| error("signal has no received replication signature"))?
    };
    if signature.len() != args.len() {
        return Err(error(
            "signal argument count does not match received signature",
        ));
    }
    for (kind, value) in signature.iter().zip(&mut args) {
        match kind.as_u64() {
            Some(28 | 69) if value.is_null() || value.get("$ref").is_some() => {
                if value.is_null() {
                    *value = json!({"$ref":null});
                }
            }
            Some(10 | 11 | 12) if value.as_f64().is_some_and(|v| v.is_finite() && v == 0.) => {}
            _ => {
                return Err(error(
                    "interaction argument does not match received signature",
                ))
            }
        }
    }
    enqueue(
        ctx,
        json!({"node":id,"event":event,"argument_types":signature,"arguments":args}),
    )
}

fn prompt_duration(ctx: &WorldRef, id: &str, override_value: Option<Value>) -> Result<f64> {
    let duration = match override_value {
        Some(Value::Number(value)) => value,
        Some(Value::Integer(value)) => value as f64,
        Some(Value::Boolean(_)) | None => {
            match world::get_property(ctx, id, "HoldDuration") {
                Ok(value) => value.as_f64().ok_or_else(|| error("ProximityPrompt.HoldDuration must be a number"))?,
                Err(_) => {
                    let local = ctx.borrow().nodes.get(id).is_some_and(|node| !node.server_owned);
                    if !local { return Err(error("ProximityPrompt.HoldDuration is unavailable in this snapshot")); }
                    world::constructor_default("ProximityPrompt", "HoldDuration")?.0.as_f64()
                        .ok_or_else(|| error("ProximityPrompt.HoldDuration constructor default is unavailable"))?
                }
            }
        }
        Some(_) => return Err(error("hold duration must be a number, boolean, or nil")),
    };
    if !duration.is_finite() || !(0.0..=86_400.0).contains(&duration) {
        return Err(error("hold duration must be finite and between 0 and 86400 seconds"));
    }
    Ok(duration)
}

fn ensure_proximity_prompt_service(ctx: &WorldRef) -> Option<String> {
    let mut world = ctx.borrow_mut();
    if let Some(id) = world.services.get("ProximityPromptService").cloned() {
        if world
            .nodes
            .get(&id)
            .is_some_and(|node| node.class_name == "ProximityPromptService" && !node.destroyed)
        {
            return Some(id);
        }
    }
    let existing = world
        .nodes
        .of_class("ProximityPromptService")
        .find(|node| !node.destroyed)
        .map(|node| node.id.clone());
    if let Some(id) = existing {
        world.services.insert("ProximityPromptService".into(), id.clone());
        return Some(id);
    }
    let game_id = world
        .nodes
        .first_live_of_class("DataModel")
        .map(|node| node.id.clone())?;
    let id = "local:service:ProximityPromptService".to_owned();
    let properties = serde_json::Map::from_iter([
        ("Archivable".to_owned(), json!(true)),
        ("Enabled".to_owned(), json!(true)),
        ("MaxPromptsVisible".to_owned(), json!(16)),
        ("MaxIndicatorsVisible".to_owned(), json!(16)),
    ]);
    let node = world::Node {
        id: id.clone(),
        class_name: "ProximityPromptService".to_owned(),
        name: "ProximityPromptService".to_owned(),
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
    world.services.insert("ProximityPromptService".into(), id.clone());
    Some(id)
}

fn is_prompt_service_enabled(ctx: &WorldRef) -> Option<String> {
    let service_id = ensure_proximity_prompt_service(ctx)?;
    let enabled = world::get_property(ctx, &service_id, "Enabled")
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    enabled.then_some(service_id)
}

fn fire_prompt_service_signal(
    lua: &Lua,
    ctx: &WorldRef,
    prompt_id: &str,
    event: &str,
    player_val: Value,
) -> Result<()> {
    let Some(service_id) = is_prompt_service_enabled(ctx) else {
        return Ok(());
    };
    let prompt = world::instance(lua, ctx, prompt_id)?;
    signals::fire(
        lua,
        ctx,
        &service_id,
        event,
        MultiValue::from_vec(vec![prompt, player_val]),
    )
}

fn prompt_service_getter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
) -> Result<Option<Value>> {
    if key == "ProximityPromptService" {
        if ctx
            .borrow()
            .nodes
            .get(id)
            .is_some_and(|n| n.class_name == "DataModel" && !n.destroyed)
        {
            if let Some(service_id) = ensure_proximity_prompt_service(ctx) {
                return world::instance(lua, ctx, &service_id).map(Some);
            }
        }
        return Ok(None);
    }
    if ctx
        .borrow()
        .nodes
        .get(id)
        .is_none_or(|n| n.class_name != "ProximityPromptService" || n.destroyed)
    {
        return Ok(None);
    }
    match key {
        "Enabled" => {
            let val = world::get_property(ctx, id, "Enabled")
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            Ok(Some(Value::Boolean(val)))
        }
        "MaxPromptsVisible" | "MaxIndicatorsVisible" => {
            let val = world::get_property(ctx, id, key)
                .ok()
                .and_then(|v| v.as_i64())
                .unwrap_or(16);
            Ok(Some(Value::Integer(val)))
        }
        _ => Ok(None),
    }
}

fn prompt_service_setter(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    value: Value,
) -> Result<bool> {
    if ctx
        .borrow()
        .nodes
        .get(id)
        .is_none_or(|n| n.class_name != "ProximityPromptService" || n.destroyed)
    {
        return Ok(false);
    }
    match key {
        "Enabled" => {
            let Value::Boolean(enabled) = value else {
                return Err(error("ProximityPromptService.Enabled must be a boolean"));
            };
            world::set_engine_property(ctx, id, "Enabled", json!(enabled), None)?;
            if lua.app_data_ref::<signals::SignalHubRef>().is_some() {
                world::emit_property_changed(lua, ctx, id, "Enabled")?;
            }
            Ok(true)
        }
        "MaxPromptsVisible" | "MaxIndicatorsVisible" => {
            let count = match value {
                Value::Integer(n) => n,
                Value::Number(n) if n.is_finite() && n.fract() == 0.0 => n as i64,
                _ => {
                    return Err(error(
                        "ProximityPromptService prompt limit must be an integer",
                    ))
                }
            };
            if !(0..=4096).contains(&count) {
                return Err(error(
                    "ProximityPromptService prompt limit must be between 0 and 4096",
                ));
            }
            world::set_engine_property(ctx, id, key, json!(count), None)?;
            if lua.app_data_ref::<signals::SignalHubRef>().is_some() {
                world::emit_property_changed(lua, ctx, id, key)?;
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn signal(lua: &Lua, ctx: &WorldRef, id: &str, name: &str) -> Result<Option<Value>> {
    let supported = match name {
        "Triggered" | "TriggerEnded" => world::is_a(ctx, id, "ProximityPrompt"),
        "PromptButtonHoldBegan" | "PromptButtonHoldEnded" => {
            world::is_a(ctx, id, "ProximityPrompt")
                || world::is_a(ctx, id, "ProximityPromptService")
        }
        "PromptTriggered" | "PromptTriggerEnded" | "PromptShown" | "PromptHidden"
        | "IndicatorShown" | "IndicatorHidden" => world::is_a(ctx, id, "ProximityPromptService"),
        "MouseClick" | "RightMouseClick" | "MouseHoverEnter" | "MouseHoverLeave" => {
            world::is_a(ctx, id, "ClickDetector")
        }
        _ => false,
    };
    if supported {
        signals::signal(lua, ctx, id, name).map(Some)
    } else {
        Ok(None)
    }
}

/// Trigger a ProximityPrompt immediately (no hold wait) as if the local
/// player activated it. Used when a synthetic click lands on a prompt.
pub(crate) fn trigger_local_prompt(lua: &Lua, ctx: &WorldRef, id: &str) -> Result<()> {
    let received = ctx
        .borrow()
        .nodes
        .get(id)
        .filter(|n| !n.destroyed)
        .map(|n| n.server_owned)
        .ok_or_else(|| error("prompt requires a live Instance"))?;
    let (player, encoded) = player(lua, ctx)?;
    signals::fire(lua, ctx, id, "Triggered", MultiValue::from_vec(vec![player.clone()]))?;
    fire_prompt_service_signal(lua, ctx, id, "PromptTriggered", player.clone())?;
    signals::fire(lua, ctx, id, "TriggerEnded", MultiValue::from_vec(vec![player.clone()]))?;
    fire_prompt_service_signal(lua, ctx, id, "PromptTriggerEnded", player)?;
    if received {
        reflected(ctx, id, "TriggeredActionReplicated", vec![encoded])?;
    }
    Ok(())
}

/// Fire a local ClickDetector click on a part hit by the cursor.
pub(crate) fn click_local_detector(lua: &Lua, ctx: &WorldRef, id: &str) -> Result<()> {
    let received = ctx
        .borrow()
        .nodes
        .get(id)
        .filter(|n| !n.destroyed)
        .map(|n| n.server_owned)
        .ok_or_else(|| error("click detector requires a live Instance"))?;
    let (player, encoded) = player(lua, ctx)?;
    if received {
        reflected(ctx, id, "MouseActionReplicated", vec![encoded, json!(0)])?;
    }
    signals::fire(lua, ctx, id, "MouseClick", MultiValue::from_vec(vec![player]))
}

pub fn install(lua: &Lua, ctx: &WorldRef) -> Result<()> {
    let _ = ensure_proximity_prompt_service(ctx);
    for key in ["ProximityPromptService", "Enabled", "MaxPromptsVisible", "MaxIndicatorsVisible"] {
        world::register_keyed_getter(ctx, key, prompt_service_getter);
    }
    for key in ["Enabled", "MaxPromptsVisible", "MaxIndicatorsVisible"] {
        world::register_keyed_setter(ctx, key, prompt_service_setter);
    }
    for key in [
        "Triggered",
        "TriggerEnded",
        "PromptTriggered",
        "PromptTriggerEnded",
        "PromptButtonHoldBegan",
        "PromptButtonHoldEnded",
        "PromptShown",
        "PromptHidden",
        "IndicatorShown",
        "IndicatorHidden",
        "MouseClick",
        "RightMouseClick",
        "MouseHoverEnter",
        "MouseHoverLeave",
    ] {
        world::register_keyed_getter(ctx, key, signal);
    }
    // UNC (and Myriad, which checks it): fireproximityprompt triggers the prompt without
    // pressing its button, so PromptButtonHoldBegan/Ended stay silent and HoldDuration is
    // left alone. A prompt received from the server still waits out its hold before the
    // trigger is sent, so the server never sees a hold shorter than the prompt asks for.
    let weak = Rc::downgrade(ctx);
    let begin = lua.create_function(move |_, (value, override_value, skip): (Value, Option<Value>, bool)| {
        let ctx = weak
            .upgrade()
            .ok_or_else(|| error("interaction world closed"))?;
        let (id, received) = node(&ctx, &value, "ProximityPrompt")?;
        if skip || !received {
            return match override_value {
                None | Some(Value::Nil | Value::Boolean(_) | Value::Integer(_) | Value::Number(_)) => Ok(0.0),
                Some(_) => Err(error("hold duration must be a number, boolean, or nil")),
            };
        }
        prompt_duration(&ctx, &id, override_value)
    })?;
    super::closures::mark_executor_closure(lua, &begin)?;
    let weak = Rc::downgrade(ctx);
    let finish = lua.create_function(move |lua, value: Value| {
        let ctx = weak
            .upgrade()
            .ok_or_else(|| error("interaction world closed"))?;
        let (id, received) = node(&ctx, &value, "ProximityPrompt")?;
        let (player, encoded) = player(lua, &ctx)?;
        if received {
            reflected(&ctx, &id, "TriggeredActionReplicated", vec![encoded])?;
        }
        signals::fire(
            lua,
            &ctx,
            &id,
            "Triggered",
            MultiValue::from_vec(vec![player.clone()]),
        )?;
        fire_prompt_service_signal(lua, &ctx, &id, "PromptTriggered", player.clone())?;
        signals::fire(
            lua,
            &ctx,
            &id,
            "TriggerEnded",
            MultiValue::from_vec(vec![player.clone()]),
        )?;
        fire_prompt_service_signal(lua, &ctx, &id, "PromptTriggerEnded", player)?;
        Ok(())
    })?;
    super::closures::mark_executor_closure(lua, &finish)?;
    let wrapper: mlua::Function = lua
        .load(
            r#"
        return function(begin, finish)
            return function(prompt, holdDuration, skip)
                if skip ~= nil and type(skip) ~= 'boolean' then
                    error('skip must be a boolean or nil', 2)
                end
                local skipHold = if skip ~= nil then skip else (holdDuration == true)
                local duration = begin(prompt, holdDuration, skipHold)
                if duration > 0 then
                    if not coroutine.isyieldable() then error('fireproximityprompt hold requires a yieldable task', 2) end
                    task.wait(duration)
                end
                return finish(prompt)
            end
        end
    "#,
        )
        .eval()?;
    super::closures::mark_executor_closure(lua, &wrapper)?;
    let fire_prompt = wrapper.call::<mlua::Function>((begin, finish))?;
    let fire_prompt =
        super::closures::wrap_executor_builtin(lua, fire_prompt, "fireproximityprompt")?;
    lua.globals().set("fireproximityprompt", fire_prompt)?;
    let weak = Rc::downgrade(ctx);
    let fire_click = lua.create_function(
        move |lua, (value, distance, event): (Value, Option<f64>, Option<String>)| {
            let ctx = weak
                .upgrade()
                .ok_or_else(|| error("interaction world closed"))?;
            let (id, received) = node(&ctx, &value, "ClickDetector")?;
            if distance.is_some_and(|v| !v.is_finite() || v < 0.) {
                return Err(error("distance must be finite and nonnegative"));
            }
            let event = event.as_deref().unwrap_or("MouseClick");
            if !matches!(
                event,
                "MouseClick" | "RightMouseClick" | "MouseHoverEnter" | "MouseHoverLeave"
            ) {
                return Err(error("invalid ClickDetector event"));
            }
            let (player, encoded) = player(lua, &ctx)?;
            if received {
                if event != "MouseClick" {
                    return Err(error(
                        "server ClickDetector action is not implemented for this event",
                    ));
                }
                reflected(&ctx, &id, "MouseActionReplicated", vec![encoded, json!(0)])?;
            }
            signals::fire(lua, &ctx, &id, event, MultiValue::from_vec(vec![player]))
        },
    )?;
    super::closures::mark_executor_closure(lua, &fire_click)?;
    lua.globals().set("fireclickdetector", fire_click)?;
    for name in ["firetouchinterest", "firetouchtransmitter"] {
        let weak = Rc::downgrade(ctx);
        let fire_touch =
            lua.create_function(move |lua, (first, second, state): (Value, Value, Value)| {
                let ctx = weak
                    .upgrade()
                    .ok_or_else(|| error("interaction world closed"))?;
                let (a, a_received) = node(&ctx, &first, "BasePart")?;
                let (b, b_received) = node(&ctx, &second, "BasePart")?;
                // UNC: the toggle is 0 / false to begin a touch and 1 / true to end it.
                let began = match state {
                    Value::Boolean(ended) => !ended,
                    Value::Integer(0) | Value::Number(0.) => true,
                    Value::Integer(1) | Value::Number(1.) => false,
                    _ => return Err(error("touch state must be 0, 1, or a boolean")),
                };
                if a == b {
                    return Ok(());
                }
                if a_received && b_received {
                    enqueue(&ctx, json!({"touch":{"first":a,"second":b,"began":began}}))?;
                }
                let signal_name = if began { "Touched" } else { "TouchEnded" };
                signals::fire(
                    lua,
                    &ctx,
                    &a,
                    signal_name,
                    MultiValue::from_vec(vec![second]),
                )?;
                signals::fire(
                    lua,
                    &ctx,
                    &b,
                    signal_name,
                    MultiValue::from_vec(vec![first]),
                )
            })?;
        super::closures::mark_executor_closure(lua, &fire_touch)?;
        lua.globals().set(name, fire_touch)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rust_host::scheduler::{self, Scheduler};
    use std::{
        cell::RefCell,
        time::{Duration, Instant},
    };

    fn setup() -> (Lua, WorldRef, scheduler::SchedulerRef) {
        let snapshot = json!({
            "version": 1,
            "sequence": 0,
            "local_player": "local-player",
            "services": {
                "Workspace": "workspace",
                "Players": "players"
            },
            "nodes": [
                {"id": "game", "class_name": "DataModel", "name": "game", "server_owned": true},
                {"id": "workspace", "class_name": "Workspace", "name": "Workspace", "parent": "game", "server_owned": true},
                {"id": "players", "class_name": "Players", "name": "Players", "parent": "game", "server_owned": true},
                {"id": "local-player", "class_name": "Player", "name": "LocalTester", "parent": "players", "server_owned": true, "properties": {"UserId": 101}}
            ]
        });
        let world = Rc::new(RefCell::new(
            world::World::from_snapshot(&snapshot, None).unwrap(),
        ));
        let lua = Lua::new();
        let sched = Rc::new(RefCell::new(Scheduler::new()));
        scheduler::install(&lua, &sched).unwrap();
        crate::rust_host::install_bindings(&lua, &world).unwrap();
        (lua, world, sched)
    }

    #[test]
    fn interaction_globals_are_marked_executor_closures_and_excluded_from_getrenv() {
        let (lua, _world, _sched) = setup();
        lua.load(
            r#"
            assert(isexecutorclosure(fireproximityprompt) == true)
            assert(isexecutorclosure(fireclickdetector) == true)
            assert(isexecutorclosure(firetouchinterest) == true)
            assert(isexecutorclosure(firetouchtransmitter) == true)
            assert(iscclosure(fireproximityprompt) == true)
            assert(not islclosure(fireproximityprompt))
            assert(not pcall(debug.getupvalues, fireproximityprompt))
            assert(iscclosure(fireclickdetector) == true)
            assert(iscclosure(firetouchinterest) == true)
            assert(iscclosure(firetouchtransmitter) == true)

            local renv = getrenv()
            assert(renv.fireproximityprompt == nil)
            assert(renv.fireclickdetector == nil)
            assert(renv.firetouchinterest == nil)
            assert(renv.firetouchtransmitter == nil)
        "#,
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn firetouchtransmitter_and_firetouchinterest_support_numeric_and_boolean_toggles() {
        let (lua, _world, sched) = setup();
        lua.load(
            r#"
            a = Instance.new("Part", workspace)
            b = Instance.new("Part", workspace)
            touch_events = {}
            a.Touched:Connect(function(other)
                assert(other == b)
                table.insert(touch_events, "begin")
            end)
            a.TouchEnded:Connect(function(other)
                assert(other == b)
                table.insert(touch_events, "end")
            end)

            firetouchinterest(a, b, 0)
            firetouchinterest(a, b, 1)
            firetouchinterest(a, b, false)
            firetouchinterest(a, b, true)
            firetouchtransmitter(a, b, 0)
            firetouchtransmitter(a, b, 1)
            firetouchtransmitter(a, b, false)
            firetouchtransmitter(a, b, true)

            -- Same-part touch is a clean no-op
            firetouchtransmitter(a, a, 0)

            -- Invalid toggles are rejected
            assert(not pcall(firetouchinterest, a, b, 2))
            assert(not pcall(firetouchtransmitter, a, b, 2))
            assert(not pcall(firetouchinterest, a, b, -1))
            assert(not pcall(firetouchtransmitter, a, b, "0"))
            assert(not pcall(firetouchinterest, a, b, nil))
        "#,
        )
        .exec()
        .unwrap();

        assert!(
            scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(50))
                .errors
                .is_empty()
        );
        let joined: String = lua
            .load("return table.concat(touch_events, ',')")
            .eval()
            .unwrap();
        assert_eq!(joined, "begin,end,begin,end,begin,end,begin,end");
    }

    #[test]
    fn fireproximityprompt_skip_and_zero_hold_fire_immediately_without_yielding() {
        let (lua, _world, sched) = setup();
        // Top-level lua.load(...).exec() runs on the main state where coroutine.isyieldable() is false.
        lua.load(
            r#"
            assert(coroutine.isyieldable() == false)
            player = game:GetService("Players").LocalPlayer

            hold_prompt = Instance.new("ProximityPrompt", workspace)
            hold_prompt.HoldDuration = 2.5

            hold_log = {}
            hold_prompt.PromptButtonHoldBegan:Connect(function(who)
                assert(who == player)
                table.insert(hold_log, "hold_began")
            end)
            hold_prompt.Triggered:Connect(function(who)
                assert(who == player)
                table.insert(hold_log, "triggered")
            end)
            hold_prompt.PromptButtonHoldEnded:Connect(function(who)
                assert(who == player)
                table.insert(hold_log, "hold_ended")
            end)

            -- A local prompt triggers at once: no hold signals, no yield, HoldDuration untouched
            fireproximityprompt(hold_prompt)
            assert(hold_prompt.HoldDuration == 2.5)
        "#,
        )
        .exec()
        .unwrap();
        assert!(
            scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(50))
                .errors
                .is_empty()
        );

        let instant_events: String = lua
            .load("return table.concat(hold_log, ',')")
            .eval()
            .unwrap();
        assert_eq!(instant_events, "triggered");
        lua.load(
            r#"
            hold_log = {}
            -- Standard 3-arg sUNC skip: fireproximityprompt(prompt, 1, true)
            fireproximityprompt(hold_prompt, 1, true)
        "#,
        )
        .exec()
        .unwrap();
        assert!(
            scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(50))
                .errors
                .is_empty()
        );
        let skip3_events: String = lua
            .load("return table.concat(hold_log, ',')")
            .eval()
            .unwrap();
        assert_eq!(skip3_events, "triggered");

        lua.load(
            r#"
            hold_log = {}
            -- 2-arg boolean skip shorthand: fireproximityprompt(prompt, true)
            fireproximityprompt(hold_prompt, true)

            -- Zero HoldDuration fires Triggered immediately without hold events or yielding
            zero_prompt = Instance.new("ProximityPrompt", workspace)
            zero_prompt.HoldDuration = 0
            zero_log = {}
            zero_prompt.PromptButtonHoldBegan:Connect(function() table.insert(zero_log, "hold_began") end)
            zero_prompt.Triggered:Connect(function() table.insert(zero_log, "triggered") end)
            zero_prompt.PromptButtonHoldEnded:Connect(function() table.insert(zero_log, "hold_ended") end)
            fireproximityprompt(zero_prompt)

            -- Invalid 3rd skip argument type errors cleanly
            assert(not pcall(function() fireproximityprompt(zero_prompt, 0, "yes") end))
        "#,
        )
        .exec()
        .unwrap();
        assert!(
            scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(50))
                .errors
                .is_empty()
        );
        let (skip2_events, zero_events): (String, String) = lua
            .load("return table.concat(hold_log, ','), table.concat(zero_log, ',')")
            .eval()
            .unwrap();
        assert_eq!(skip2_events, "triggered");
        assert_eq!(zero_events, "triggered");
    }

    #[test]
    fn proximity_prompt_service_properties_and_signals_follow_enabled_state() {
        let (lua, _world, sched) = setup();
        lua.load(
            r#"
            pps = game:GetService("ProximityPromptService")
            assert(pps ~= nil and pps.ClassName == "ProximityPromptService" and pps.Parent == game)
            assert(game:FindService("ProximityPromptService") == pps)
            assert(game.ProximityPromptService == pps)
            assert(pps.Enabled == true)
            assert(pps.MaxPromptsVisible == 16)

            pps.MaxPromptsVisible = 8
            assert(pps.MaxPromptsVisible == 8)
            -- Roblox (checked with oc-luau): bool properties take any value by truthiness,
            -- and int properties truncate.
            pps.Enabled = "yes"
            assert(pps.Enabled == true)
            assert(not pcall(function() pps.MaxPromptsVisible = -1 end))
            pps.MaxPromptsVisible = 8.9
            assert(pps.MaxPromptsVisible == 8)

            player = game:GetService("Players").LocalPlayer
            instant_prompt = Instance.new("ProximityPrompt", workspace)
            instant_prompt.HoldDuration = 0

            hold_prompt = Instance.new("ProximityPrompt", workspace)
            hold_prompt.HoldDuration = 0.02

            service_log = {}
            prompt_log = {}

            pps.PromptButtonHoldBegan:Connect(function(p, who)
                table.insert(service_log, "hold_began:" .. tostring(p == hold_prompt) .. ":" .. tostring(who == player))
            end)
            pps.PromptButtonHoldEnded:Connect(function(p, who)
                table.insert(service_log, "hold_ended:" .. tostring(p == hold_prompt) .. ":" .. tostring(who == player))
            end)
            pps.PromptTriggered:Connect(function(p, who)
                table.insert(service_log, "triggered:" .. p.Name .. ":" .. tostring(who == player))
            end)
            pps.PromptTriggerEnded:Connect(function(p, who)
                table.insert(service_log, "ended:" .. p.Name .. ":" .. tostring(who == player))
            end)
            instant_prompt.Triggered:Connect(function(who)
                table.insert(prompt_log, "instant:" .. tostring(who == player))
            end)

            instant_prompt.Name = "Instant"
            hold_prompt.Name = "Hold"

            fireproximityprompt(instant_prompt)
            task.spawn(function()
                fireproximityprompt(hold_prompt)
            end)
        "#,
        )
        .exec()
        .unwrap();

        let start = Instant::now();
        assert!(scheduler::step(&lua, &sched, start, Duration::from_millis(50))
            .errors
            .is_empty());
        assert!(scheduler::step(
            &lua,
            &sched,
            start + Duration::from_millis(30),
            Duration::from_millis(50)
        )
        .errors
        .is_empty());
        assert!(scheduler::step(
            &lua,
            &sched,
            start + Duration::from_millis(35),
            Duration::from_millis(50)
        )
        .errors
        .is_empty());

        let (service_events, prompt_events): (String, String) = lua
            .load("return table.concat(service_log, ','), table.concat(prompt_log, ',')")
            .eval()
            .unwrap();
        assert_eq!(
            service_events,
            "triggered:Instant:true,ended:Instant:true,triggered:Hold:true,ended:Hold:true"
        );
        assert_eq!(prompt_events, "instant:true");

        // When ProximityPromptService.Enabled is false, service signals stay silent
        lua.load(
            r#"
            pps.Enabled = false
            assert(pps.Enabled == false)
            fireproximityprompt(instant_prompt)
        "#,
        )
        .exec()
        .unwrap();
        assert!(scheduler::step(
            &lua,
            &sched,
            start + Duration::from_millis(40),
            Duration::from_millis(50)
        )
        .errors
        .is_empty());

        let (service_count, prompt_count): (usize, usize) = lua
            .load("return #service_log, #prompt_log")
            .eval()
            .unwrap();
        assert_eq!(service_count, 4);
        assert_eq!(prompt_count, 2);
    }
}
