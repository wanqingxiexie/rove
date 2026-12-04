use super::world::{
    children, emit, get_property, instance, instance_id, register_method, set_property, World,
    WorldRef,
};
use mlua::{Lua, MultiValue, Value};
use serde_json::{json, Value as Json};
use std::{cell::RefCell, rc::Rc};

fn fixture() -> WorldRef {
    let snapshot = json!({"version":1,"sequence":3,"services":{"Workspace":"ws"},"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{},"server_owned":true},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{"Gravity":196.2},"server_owned":true},
        {"id":"p","class_name":"Part","name":"Part","parent":"ws","properties":{"Anchored":false},"server_owned":true}
    ]});
    Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()))
}

#[test]
fn instance_tostring_uses_current_name_independent_of_parent_identity() {
    let lua = Lua::new();
    let ctx = fixture();
    super::world::install(&lua, &ctx).unwrap();
    lua.load(r#"
        local part = workspace.Part
        assert(tostring(part) == 'Part')
        assert(workspace:GetFullName() == 'Workspace')
        assert(part:GetFullName() == 'Workspace.Part')
        part.Name = 'renamed'
        assert(tostring(part) == 'renamed')
        part.Parent = nil
        assert(tostring(part) == 'renamed')
        assert(part:GetFullName() == 'renamed')
        part:Destroy()
        assert(tostring(part) == 'renamed')
        local humanoid = Instance.new('Humanoid')
        humanoid.Parent = workspace
        local function capture() return humanoid end
        assert(tostring(capture()) == 'Humanoid')
        local folder = Instance.new('Folder')
        folder.Name = 'detached'
        humanoid.Parent = folder
        assert(humanoid:GetFullName() == 'detached.Humanoid')
    "#).exec().unwrap();
}

#[test]
fn player_character_default_is_nil_only_for_complete_received_creates() {
    use crate::{engine_world_projection::ProjectionContext, engine_world_view::SharedWorldView};
    use rove_client_core::{schema::Schema, world::WorldStore};
    use std::collections::HashMap;

    let snapshot = json!({"version":1,"sequence":1,"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"complete","class_name":"Player","name":"Complete","parent":"game",
            "received_creation_complete":true,"properties":{}},
        {"id":"explicit_nil","class_name":"Player","name":"ExplicitNil","parent":"game",
            "received_creation_complete":true,"properties":{"Character":null}},
        {"id":"explicit_ref","class_name":"Player","name":"ExplicitRef","parent":"game",
            "received_creation_complete":true,"properties":{"Character":{"$ref":"character"}}},
        {"id":"partial","class_name":"Player","name":"Partial","parent":"game",
            "received_creation_complete":false,"properties":{}},
        {"id":"character","class_name":"Model","name":"Character","parent":"game","properties":{}}
    ]});
    let schema = Schema {
        version: 3,
        flags: 0,
        enums: vec![],
        classes: vec![],
        properties: vec![],
        events: vec![],
        strings: vec![],
        names: vec![],
        lr_types: vec![],
        parent_property_id: 0,
        decoded_bytes: 0,
    };
    let projection = ProjectionContext::new(&schema, HashMap::new()).unwrap();
    let store = WorldStore::from_snapshot(&snapshot).unwrap();
    let view = SharedWorldView::projected(store.view(), projection);

    for shared in [false, true] {
        let world = Rc::new(RefCell::new(
            World::from_snapshot(&snapshot, shared.then_some(&view)).unwrap(),
        ));
        assert_eq!(
            get_property(&world, "complete", "Character").unwrap(),
            Json::Null
        );
        assert_eq!(
            get_property(&world, "explicit_nil", "Character").unwrap(),
            Json::Null
        );
        assert_eq!(
            get_property(&world, "explicit_ref", "Character").unwrap(),
            json!({"$ref":"character"})
        );
        assert!(get_property(&world, "partial", "Character").is_err());
    }
}

#[test]
fn received_complete_player_defaults_match_pinned_values_and_explicit_receipts() {
    use crate::{engine_world_projection::ProjectionContext, engine_world_view::SharedWorldView};
    use rove_client_core::{schema::Schema, world::WorldStore};
    use std::collections::HashMap;

    let snapshot = json!({"version":1,"sequence":1,"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"defaults","class_name":"Player","name":"Defaults","parent":"game",
            "received_creation_complete":true,"properties":{}},
        {"id":"explicit","class_name":"Player","name":"Explicit","parent":"game",
            "received_creation_complete":true,"properties":{
                "CameraMinZoomDistance":3.0,"DevEnableMouseLock":false,
                "CameraMode":{"$enum":{"type":"CameraMode","name":"LockFirstPerson","value":1}}}},
        {"id":"partial","class_name":"Player","name":"Partial","parent":"game",
            "received_creation_complete":false,"properties":{}}
    ]});
    let schema = Schema {
        version: 3,
        flags: 0,
        enums: vec![],
        classes: vec![],
        properties: vec![],
        events: vec![],
        strings: vec![],
        names: vec![],
        lr_types: vec![],
        parent_property_id: 0,
        decoded_bytes: 0,
    };
    let projection = ProjectionContext::new(&schema, HashMap::new()).unwrap();
    let store = WorldStore::from_snapshot(&snapshot).unwrap();
    let view = SharedWorldView::projected(store.view(), projection);
    let defaults = [
        ("CameraMinZoomDistance", json!(0.5)),
        ("CameraMaxZoomDistance", json!(400.0)),
        ("DevEnableMouseLock", json!(true)),
        (
            "CameraMode",
            json!({"$enum":{"type":"CameraMode","name":"Classic","value":0}}),
        ),
        (
            "DevCameraOcclusionMode",
            json!({"$enum":{"type":"DevCameraOcclusionMode","name":"Zoom","value":0}}),
        ),
        (
            "DevComputerCameraMode",
            json!({"$enum":{"type":"DevComputerCameraMovementMode","name":"UserChoice","value":0}}),
        ),
        (
            "DevTouchCameraMode",
            json!({"$enum":{"type":"DevTouchCameraMovementMode","name":"UserChoice","value":0}}),
        ),
        (
            "DevComputerMovementMode",
            json!({"$enum":{"type":"DevComputerMovementMode","name":"UserChoice","value":0}}),
        ),
        (
            "DevTouchMovementMode",
            json!({"$enum":{"type":"DevTouchMovementMode","name":"UserChoice","value":0}}),
        ),
    ];

    for shared in [false, true] {
        let world = Rc::new(RefCell::new(
            World::from_snapshot(&snapshot, shared.then_some(&view)).unwrap(),
        ));
        for (key, expected) in &defaults {
            assert_eq!(
                get_property(&world, "defaults", key).unwrap(),
                expected.clone(),
                "{key}, shared={shared}"
            );
        }
        assert_eq!(
            get_property(&world, "explicit", "CameraMinZoomDistance").unwrap(),
            json!(3.0)
        );
        assert_eq!(
            get_property(&world, "explicit", "DevEnableMouseLock").unwrap(),
            json!(false)
        );
        assert_eq!(
            get_property(&world, "explicit", "CameraMode").unwrap(),
            json!({"$enum":{"type":"CameraMode","name":"LockFirstPerson","value":1}})
        );
        for (key, _) in &defaults {
            assert!(
                get_property(&world, "partial", key).is_err(),
                "{key}, shared={shared}"
            );
        }
    }
}

#[test]
fn completed_received_models_get_private_initial_scale_one() -> mlua::Result<()> {
    use crate::{engine_world_projection::ProjectionContext, engine_world_view::SharedWorldView};
    use rove_client_core::{schema::Schema, world::WorldStore};
    use std::collections::HashMap;

    let snapshot = json!({"version":1,"sequence":1,"services":{"Workspace":"ws"},"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{}},
        {"id":"model","class_name":"Model","name":"Model","parent":"ws",
            "received_creation_complete":true,"properties":{}},
        {"id":"actor","class_name":"Actor","name":"Actor","parent":"ws",
            "received_creation_complete":true,"properties":{}},
        {"id":"explicit","class_name":"Model","name":"Explicit","parent":"ws",
            "received_creation_complete":true,"properties":{"Scale":2.5}},
        {"id":"partial","class_name":"Model","name":"Partial","parent":"ws",
            "received_creation_complete":false,"properties":{}},
        {"id":"part","class_name":"Part","name":"Part","parent":"model",
            "received_creation_complete":true,"properties":{
                "Size":{"$vector3":[2.0,3.0,4.0]},
                "CFrame":{"$cframe":{"position":[1,2,3],"rotation":[1,0,0,0,1,0,0,0,1]}}}}
    ]});
    let schema = Schema {
        version: 3,
        flags: 0,
        enums: vec![],
        classes: vec![],
        properties: vec![],
        events: vec![],
        strings: vec![],
        names: vec![],
        lr_types: vec![],
        parent_property_id: 0,
        decoded_bytes: 0,
    };
    let projection = ProjectionContext::new(&schema, HashMap::new()).unwrap();
    let store = WorldStore::from_snapshot(&snapshot).unwrap();
    let view = SharedWorldView::projected(store.view(), projection);

    for shared in [false, true] {
        let world = Rc::new(RefCell::new(
            World::from_snapshot(&snapshot, shared.then_some(&view)).unwrap(),
        ));
        let before_size = get_property(&world, "part", "Size").unwrap();
        let before_frame = get_property(&world, "part", "CFrame").unwrap();
        let lua = Lua::new();
        super::world::install(&lua, &world)?;
        super::movement::install(&lua, &world)?;
        lua.load(r#"
            assert(workspace.Model:GetScale() == 1)
            assert(workspace.Actor:GetScale() == 1)
            assert(workspace.Explicit:GetScale() == 2.5)
            assert(not pcall(function() return workspace.Model.Scale end))
            assert(not pcall(function() workspace.Model.Scale = 2 end))
            assert(not pcall(function() return workspace.Partial:GetScale() end))
        "#).exec()?;
        assert_eq!(get_property(&world, "part", "Size").unwrap(), before_size);
        assert_eq!(
            get_property(&world, "part", "CFrame").unwrap(),
            before_frame
        );
    }
    Ok(())
}

#[test]
fn received_character_reference_still_fires_character_added() -> mlua::Result<()> {
    use std::time::{Duration, Instant};

    let snapshot = json!({"version":1,"sequence":1,"services":{"Players":"players"},
    "nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"players","class_name":"Players","name":"Players","parent":"game","properties":{}},
        {"id":"player","class_name":"Player","name":"Tester","parent":"players",
            "received_creation_complete":true,"properties":{}}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    let scheduler = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &scheduler)?;
    super::signals::install(&lua, &world)?;
    super::world::install(&lua, &world)?;
    lua.load(
        r#"
        local player = game:GetService("Players"):FindFirstChild("Tester")
        added = nil
        player.CharacterAdded:Connect(function(character) added = character end)
    "#,
    )
    .exec()?;

    let delta = json!({"version":1,"delta":true,"sequence":3,"actions":[
        {"sequence":2,"kind":"create","node":{"id":"character","class_name":"Model",
            "name":"Character","parent":"game","received_creation_complete":true,"properties":{}}},
        {"sequence":3,"kind":"set","id":"player","property":"Character","value":{"$ref":"character"}}
    ]});
    super::world::apply_delta_with_lua(&lua, &world, &delta, None)?;
    for _ in 0..3 {
        let report =
            super::scheduler::step(&lua, &scheduler, Instant::now(), Duration::from_millis(20));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
    assert!(lua
        .load("return added == game:FindFirstChild('Character')")
        .eval::<bool>()?);
    Ok(())
}

fn transaction_state(world: &WorldRef) -> Json {
    let order = super::world::ordered_ids(world);
    let world = world.borrow();
    let nodes = world
        .nodes
        .iter()
        .map(|(id, node)| {
            (
                id.clone(),
                json!({
                    "id":node.id, "class":node.class_name, "name":node.name, "parent":node.parent,
                    "destroyed":node.destroyed, "server_owned":node.server_owned,
                    "properties":node.properties, "overrides":node.local_overrides,
                    "attributes":node.attributes, "attributes_known":node.attributes_known,
                    "revisions":node.revisions, "local_revision":node.local_revision,
                    "tags":node.collection_tags, "tags_known":node.collection_tags_known,
                }),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    json!({"nodes":nodes,"order":order,"services":world.services,
        "snapshot":world.snapshot,"sequence":world.sequence,"effects":world.effects})
}

#[test]
fn failed_receipt_restores_repeated_edits_creates_and_reparented_destroy_subtrees() {
    let world = fixture();
    world.borrow_mut().apply_delta(&json!({"version":1,"delta":true,"sequence":5,"actions":[
        {"kind":"create","sequence":4,"node":{"id":"folder","class_name":"Folder","parent":"ws"}},
        {"kind":"create","sequence":5,"node":{"id":"child","class_name":"Part","parent":"p"}}
    ]}), None).unwrap();
    world
        .borrow_mut()
        .nodes
        .get_mut("p")
        .unwrap()
        .local_overrides
        .insert("Name".into(), json!("local name"));
    let before = transaction_state(&world);
    let error = world.borrow_mut().apply_delta(&json!({"version":1,"delta":true,"sequence":14,"actions":[
        {"kind":"set","sequence":6,"id":"p","fields":{"Parent":{"$ref":"folder"},"Name":"renamed"}},
        {"kind":"attribute","sequence":7,"id":"p","attribute_update":{"name":"score","known":true,"value":42}},
        {"kind":"set_tags","sequence":8,"id":"p","tags":["changed"]},
        {"kind":"destroy","sequence":9,"id":"folder"},
        {"kind":"create","sequence":10,"node":{"id":"p","class_name":"Folder","parent":"ws"}},
        {"kind":"create","sequence":11,"node":{"id":"new","class_name":"Folder","parent":"p"}},
        {"kind":"set","sequence":12,"id":"new","property":"Name","value":"changed twice"},
        {"kind":"create","sequence":13,"node":{"id":"new","class_name":"Part","parent":"ws"}},
        {"kind":"unsupported","sequence":14}
    ]}), None).unwrap_err();
    assert!(error.contains("unsupported"));
    assert_eq!(transaction_state(&world), before);
}

#[test]
fn late_service_failure_restores_metadata_service_parent_and_graph() {
    let world = fixture();
    world
        .borrow_mut()
        .apply_delta(
            &json!({"version":1,"delta":true,"sequence":4,"actions":[
        {"kind":"create","sequence":4,"node":{"id":"ws2","class_name":"Workspace","parent":null}}
    ],"chat_enabled":false}),
            None,
        )
        .unwrap();
    let before = transaction_state(&world);
    let error = world
        .borrow_mut()
        .apply_delta(
            &json!({"version":1,"delta":true,"sequence":5,
                "chat_enabled":true,"new_metadata":"must disappear",
                "services":{"Workspace":"ws2","ZMissingService":"missing"},
                "actions":[{"kind":"set","sequence":5,"id":"p","property":"Name","value":"changed"}]
            }),
            None,
        )
        .unwrap_err();
    assert!(error.contains("service reference"));
    assert_eq!(transaction_state(&world), before);
}

#[test]
fn successful_small_receipt_preserves_untouched_node_allocations_and_local_effects() {
    let world = fixture();
    let untouched_name = world.borrow().nodes["ws"].name.as_ptr();
    world
        .borrow_mut()
        .effects
        .insert("pending".into(), json!(["keep"]));
    world
        .borrow_mut()
        .apply_delta(
            &json!({"version":1,"delta":true,"sequence":4,"actions":[
                {"kind":"set","sequence":4,"id":"p","fields":{"Name":"updated","Anchored":true}}
            ]}),
            None,
        )
        .unwrap();
    let state = world.borrow();
    assert_eq!(
        state.nodes["ws"].name.as_ptr(),
        untouched_name,
        "a small receipt must not copy unrelated node payloads"
    );
    assert_eq!(state.nodes["p"].name, "updated");
    assert_eq!(state.nodes["p"].properties["Anchored"], json!(true));
    assert_eq!(state.nodes["p"].revisions["Anchored"], json!(4));
    assert_eq!(state.effects["pending"], json!(["keep"]));
    assert_eq!(state.sequence, 4);
}

#[test]
fn cached_children_remain_ordered_independent_and_fresh_after_mutation_and_fork() {
    let world = fixture();
    let mut first = children(&world, "ws");
    first.clear();
    assert_eq!(children(&world, "ws"), vec!["p"]);
    world.borrow_mut().nodes.get_mut("p").unwrap().parent = Some("game".into());
    assert!(children(&world, "ws").is_empty());
    assert_eq!(children(&world, "game"), vec!["ws", "p"]);
    for node in world.borrow_mut().nodes.values_mut() {
        if node.id == "p" {
            node.parent = Some("ws".into());
        }
    }
    assert_eq!(children(&world, "game"), vec!["ws"]);
    assert_eq!(children(&world, "ws"), vec!["p"]);
    let fork = Rc::new(RefCell::new(world.borrow().fork_for_vm()));
    fork.borrow_mut().nodes.get_mut("p").unwrap().destroyed = true;
    assert!(children(&fork, "ws").is_empty());
    assert_eq!(children(&world, "ws"), vec!["p"]);
    let before = transaction_state(&world);
    assert!(world
        .borrow_mut()
        .apply_delta(
            &json!({"version":1,"delta":true,"sequence":5,"actions":[
                {"kind":"destroy","sequence":4,"id":"p"},
                {"kind":"set","sequence":5,"id":"missing","property":"Name","value":"invalid"}
            ]}),
            None
        )
        .is_err());
    assert_eq!(transaction_state(&world), before);
    assert_eq!(children(&world, "ws"), vec!["p"]);
}

#[test]
fn authored_create_reparent_and_destroy_invalidate_sibling_cache() {
    let world = fixture();
    let lua = Lua::new();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    lua.load(
        r#"
        assert(#workspace:GetChildren() == 1)
        local folder = Instance.new('Folder', workspace)
        local children = workspace:GetChildren()
        assert(#children == 2 and children[1].Name == 'Part' and children[2] == folder)
        folder.Parent = game
        assert(#workspace:GetChildren() == 1)
        folder.Parent = workspace
        assert(#workspace:GetChildren() == 2)
        folder:Destroy()
        assert(#workspace:GetChildren() == 1)
    "#,
    )
    .exec()
    .unwrap();
}

#[test]
fn local_constructors_and_service_bootstrap_preserve_existing_snapshot_ids() {
    let snapshot = json!({"version":1,"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"local:1","class_name":"Folder","name":"KeepMe","parent":"game",
         "server_owned":false,"properties":{"Archivable":true}}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    super::world::install(&lua, &world).unwrap();
    super::services::install(&lua, &world).unwrap();
    lua.load(
        r#"
        local original = game:FindFirstChild('KeepMe')
        local created = Instance.new('Folder', game)
        local cloned = original:Clone()
        local settings = UserSettings()
        assert(original.Name == 'KeepMe' and original.Parent == game)
        assert(original ~= created and original ~= cloned)
        assert(settings:IsA('UserSettings'))
    "#,
    )
    .exec()
    .unwrap();
    assert_eq!(world.borrow().nodes["local:1"].class_name, "Folder");
    assert_eq!(world.borrow().nodes["local:1"].name, "KeepMe");
}

#[test]
fn registered_service_roots_are_parented_to_game_on_snapshot_and_delta() {
    let snapshot = json!({"version":1,"sequence":3,"services":{"Workspace":"ws"},"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":null,"properties":{}},
        {"id":"ws2","class_name":"Workspace","name":"Workspace2","parent":null,"properties":{}}
    ]});
    let mut world = World::from_snapshot(&snapshot, None).unwrap();
    assert_eq!(world.nodes["ws"].parent.as_deref(), Some("game"));

    world
        .apply_delta(
            &json!({"version":1,"delta":true,"sequence":4,"actions":[],"services":{"Workspace":"ws2"}}),
            None,
        )
        .unwrap();
    assert_eq!(world.services["Workspace"], "ws2");
    assert_eq!(world.nodes["ws2"].parent.as_deref(), Some("game"));
}

#[test]
fn reads_received_property_and_reports_missing_without_fabricating_values() {
    let world = fixture();
    assert_eq!(get_property(&world, "p", "Anchored").unwrap(), json!(false));
    assert!(get_property(&world, "p", "Color")
        .unwrap_err()
        .to_string()
        .contains("unavailable in snapshot"));
}

#[test]
fn writes_are_local_overrides_with_expected_mutation_shape() {
    let world = fixture();
    let lua = Lua::new();
    super::signals::install(&lua, &world).unwrap();
    set_property(&lua, &world, "p", "Anchored", json!(true)).unwrap();
    assert_eq!(get_property(&world, "p", "Anchored").unwrap(), json!(true));
    assert_eq!(
        world.borrow().effects["mutations"][0],
        json!({"kind":"set","id":"p","property":"Anchored","value":true})
    );
    assert!(world.borrow().nodes["p"].server_owned);
}

#[test]
fn instance_handles_are_identity_cached_and_hierarchy_is_indexed() {
    let lua = Lua::new();
    let world = fixture();
    let first = instance(&lua, &world, "p").unwrap();
    let second = instance(&lua, &world, "p").unwrap();
    assert_eq!(instance_id(&first), Some("p".into()));
    assert_eq!(instance_id(&second), Some("p".into()));
    let Value::UserData(a) = first else {
        panic!("expected instance userdata")
    };
    let Value::UserData(b) = second else {
        panic!("expected instance userdata")
    };
    assert!(a.to_pointer() == b.to_pointer());
    assert_eq!(children(&world, "ws"), vec!["p"]);
}

#[test]
fn attribute_knowledge_and_deltas_preserve_server_record_ownership() {
    let snapshot = json!({"version":1,"sequence":4,"nodes":[
        {"id":"x","class_name":"Folder","name":"x","parent":null,"attributes_known":true,"attributes":{"tag":"ok"},"properties":{},"server_owned":true}
    ]});
    let mut world = World::from_snapshot(&snapshot, None).unwrap();
    world
        .apply_delta(
            &json!({"version":1,"delta":true,"sequence":5,"actions":[
                {"kind":"set","sequence":5,"id":"x","property":"Name","value":"renamed"}
            ]}),
            None,
        )
        .unwrap();
    assert_eq!(world.nodes["x"].name, "renamed");
    assert!(world.nodes["x"].server_owned);
    assert_eq!(world.nodes["x"].attributes["tag"], json!("ok"));
}

#[test]
fn effect_emitter_appends_without_replacing_prior_entries() {
    let world = fixture();
    emit(&world, "events", json!({"kind":"one"}));
    emit(&world, "events", json!({"kind":"two"}));
    assert_eq!(
        world.borrow().effects["events"].as_array().unwrap().len(),
        2
    );
}

#[test]
fn root_globals_follow_replacement_removal_and_restore_after_property_updates() {
    let world = fixture();
    let lua = Lua::new();
    super::world::install(&lua, &world).unwrap();
    lua.load("original=game; old_workspace=workspace; game=nil; workspace=nil")
        .exec()
        .unwrap();
    super::world::apply_delta_with_lua(
        &lua,
        &world,
        &json!({"version":1,"delta":true,"sequence":4,
        "actions":[{"kind":"set","sequence":4,"id":"p","fields":{"Anchored":true}}]}),
        None,
    )
    .unwrap();
    assert!(lua
        .load("return game==original and workspace==old_workspace")
        .eval::<bool>()
        .unwrap());
    // A repeated ID can replace the root without changing the world size.
    super::world::apply_delta_with_lua(&lua,&world,&json!({"version":1,"delta":true,"sequence":5,
        "actions":[{"kind":"create","sequence":5,"node":{"id":"game","class_name":"Folder","name":"replaced"}}]}),None).unwrap();
    assert!(lua.load("return game==nil").eval::<bool>().unwrap());
    super::world::apply_delta_with_lua(&lua,&world,&json!({"version":1,"delta":true,"sequence":6,
        "actions":[{"kind":"create","sequence":6,"node":{"id":"game","class_name":"DataModel","name":"returned"}}]}),None).unwrap();
    assert_eq!(
        lua.load("return game.Name").eval::<String>().unwrap(),
        "returned"
    );
    // Mutations through the raw world API invalidate the cached sequence too.
    world
        .borrow_mut()
        .apply_delta(
            &json!({"version":1,"delta":true,"sequence":7,
        "actions":[{"kind":"create","sequence":7,"node":{"id":"game","class_name":"Folder"}}]}),
            None,
        )
        .unwrap();
    super::world::apply_delta_with_lua(
        &lua,
        &world,
        &json!({"version":1,"delta":true,"sequence":8,
        "actions":[{"kind":"set","sequence":8,"id":"p","fields":{"Anchored":false}}]}),
        None,
    )
    .unwrap();
    assert!(lua.load("return game==nil").eval::<bool>().unwrap());
}

#[test]
fn loaded_is_fired_on_the_same_preferred_datamodel_exposed_as_game() {
    use std::time::{Duration, Instant};
    let world = Rc::new(RefCell::new(
        World::from_snapshot(
            &json!({"version":1,"sequence":0,"nodes":[
                {"id":"__world_snapshot_datamodel__","class_name":"DataModel","name":"fallback"}
            ]}),
            None,
        )
        .unwrap(),
    ));
    world.borrow_mut().apply_delta(&json!({"version":1,"delta":true,"sequence":1,"actions":[
        {"kind":"create","sequence":1,"node":{"id":"real","class_name":"DataModel","name":"received"}}
    ]}),None).unwrap();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::world::install(&lua, &world).unwrap();
    lua.load(
        "assert(game.Name=='received'); loaded=0; game.Loaded:Connect(function() loaded+=1 end)",
    )
    .exec()
    .unwrap();
    super::world::apply_delta_with_lua(
        &lua,
        &world,
        &json!({"version":1,"delta":true,"sequence":2,
        "initial_replication_complete":true,"actions":[]}),
        None,
    )
    .unwrap();
    let step = super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(step.errors.is_empty(), "{:?}", step.errors);
    assert_eq!(lua.globals().get::<i64>("loaded").unwrap(), 1);
    super::world::apply_delta_with_lua(
        &lua,
        &world,
        &json!({"version":1,"delta":true,"sequence":3,
        "actions":[{"kind":"destroy","sequence":3,"id":"real"}]}),
        None,
    )
    .unwrap();
    assert_eq!(
        lua.load("return game.Name").eval::<String>().unwrap(),
        "fallback"
    );
}

#[test]
fn registered_methods_strip_only_the_receiver() {
    fn echo(_lua: &Lua, _ctx: &WorldRef, _id: &str, args: MultiValue) -> mlua::Result<MultiValue> {
        Ok(args)
    }

    let lua = Lua::new();
    let world = fixture();
    register_method(&world, "Part", "Echo", echo);
    super::world::install(&lua, &world).unwrap();
    lua.globals()
        .set("part", instance(&lua, &world, "p").unwrap())
        .unwrap();

    let returned: Value = lua.load("return part:Echo(part)").eval().unwrap();
    assert!(matches!(returned, Value::UserData(_)));

    let error = lua
        .load("return part.Echo('payload')")
        .eval::<Value>()
        .unwrap_err();
    assert!(error.to_string().contains("Expected ':' not '.' calling member function Echo"));
}

#[test]
fn actor_world_sync_preserves_actor_local_nodes_and_overrides() {
    let root = fixture();
    let actor = Rc::new(RefCell::new(root.borrow().fork_for_actor("abc")));
    let lua = Lua::new();
    super::signals::install(&lua, &actor).unwrap();
    super::world::install(&lua, &actor).unwrap();
    let local = super::world::create_instance(&lua, &actor, "Folder", Some("ws")).unwrap();
    let actor_id = instance_id(&local).unwrap();
    assert!(actor_id.starts_with("local:actor:616263:"));
    actor
        .borrow_mut()
        .nodes
        .get_mut("p")
        .unwrap()
        .local_overrides
        .insert("Anchored".into(), json!(true));

    {
        let mut root = root.borrow_mut();
        root.nodes
            .get_mut("p")
            .unwrap()
            .revisions
            .insert("Anchored".into(), 8);
        root.sequence = 8;
    }
    actor.borrow_mut().sync_actor_fork(&root.borrow());

    assert!(actor.borrow().nodes.contains_key(&actor_id));
    assert_eq!(
        actor.borrow().nodes["p"].local_overrides["Anchored"],
        json!(true)
    );
    assert_eq!(actor.borrow().nodes["p"].revisions["Anchored"], json!(8));
    assert_eq!(actor.borrow().sequence, 8);
    assert_eq!(actor.borrow().nodes[&actor_id].class_name, "Folder");
    assert_eq!(actor.borrow().nodes[&actor_id].name, "Folder");
    assert_eq!(
        actor.borrow().nodes[&actor_id].parent.as_deref(),
        Some("ws")
    );
    assert!(super::world::ordered_ids(&actor).contains(&actor_id));
}

#[test]
fn actor_sync_keeps_untouched_received_records_lazy() {
    use crate::{engine_world_projection::ProjectionContext, engine_world_view::SharedWorldView};
    use rove_client_core::{schema::Schema, world::WorldStore};
    use std::collections::HashMap;
    let mut nodes = vec![json!({"id":"ws","class_name":"Workspace","name":"Workspace"})];
    for i in 0..1000 {
        nodes.push(json!({"id":format!("p{i}"),"class_name":"Part","name":"Part","parent":"ws","properties":{"Anchored":false}}));
    }
    let store =
        WorldStore::from_snapshot(&json!({"version":1,"sequence":0,"nodes":nodes})).unwrap();
    let schema = Schema {
        version: 3,
        flags: 0,
        enums: vec![],
        classes: vec![],
        properties: vec![],
        events: vec![],
        strings: vec![],
        names: vec![],
        lr_types: vec![],
        parent_property_id: 0,
        decoded_bytes: 0,
    };
    let view = SharedWorldView::projected(
        store.view(),
        ProjectionContext::new(&schema, HashMap::new()).unwrap(),
    );
    let root =
        World::from_snapshot(&json!({"version":1,"sequence":0,"nodes":[]}), Some(&view)).unwrap();
    let mut actor = root.fork_for_actor("worker");
    // Runtime setup may materialize service headers; none of the parts should
    // need a wrapper until a script actually reads or writes one.
    let baseline = root.nodes.materialized_count();
    for i in 0..1000 {
        assert!(root.nodes.peek(&format!("p{i}")).is_none());
    }
    actor.sync_actor_fork(&root);
    assert_eq!(actor.nodes.materialized_count(), baseline);
    assert!(actor.nodes.peek("p999").is_none());
    assert_eq!(actor.nodes.materialized_count(), baseline);
    actor
        .nodes
        .get_mut("p0")
        .unwrap()
        .local_overrides
        .insert("Anchored".into(), json!(true));
    actor.sync_actor_fork(&root);
    assert_eq!(actor.nodes.materialized_count(), baseline + 1);
    assert_eq!(actor.nodes["p0"].local_overrides["Anchored"], json!(true));
    assert_eq!(root.nodes.materialized_count(), baseline);
}

#[test]
fn instance_query_descendants_matches_snapshot_classes_names_properties_and_relations() {
    let snapshot = json!({"version":1,"sequence":1,"services":{"Workspace":"ws"},"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{}},
        {"id":"actor","class_name":"Actor","name":"Actor","parent":"ws","properties":{}},
        {"id":"part","class_name":"Part","name":"Probe","parent":"actor","properties":{"Anchored":false},"collection_tags":["probe"]},
        {"id":"other","class_name":"Part","name":"Other","parent":"ws","properties":{"Anchored":true}}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    super::world::install(&lua, &world).unwrap();
    let result: bool = lua
        .load(
            r#"
        local direct = workspace:QueryDescendants("> Actor > Part#Probe[Anchored=false]")
        assert(#direct == 1 and direct[1].Name == "Probe")
        local has = workspace:QueryDescendants("Actor:has(Part)")
        assert(#has == 1 and has[1].ClassName == "Actor")
        local not_other = workspace:QueryDescendants("Part:not(#Other)")
        assert(#not_other == 1 and not_other[1].Name == "Probe")
        return true
    "#,
        )
        .eval()
        .unwrap();
    assert!(result);
}

#[test]
fn thread_identity_capabilities_gate_data_cost_player_creation_and_player_writes() {
    use std::time::{Duration, Instant};
    let snapshot = json!({"version":1,"sequence":0,"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","properties":{}}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    let scheduler = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &scheduler).unwrap();
    super::world::install(&lua, &world).unwrap();
    let script = lua.load(r#"
        setthreadidentity(0)
        local ok, message = pcall(function() return game.DataCost end)
        assert(not ok and string.find(tostring(message), 'lacking capability LocalUser', 1, true))

        -- Roblox (checked): a secured method can be indexed (always the same
        -- function) but calling it without the capability fails, whatever self is.
        setthreadidentity(2)
        local getDebugId = game.GetDebugId
        assert(type(getDebugId) == 'function' and game.GetDebugId == getDebugId)
        ok, message = pcall(getDebugId, game)
        assert(not ok and tostring(message) == "The current thread cannot call 'GetDebugId' (lacking capability Plugin)")
        ok, message = pcall(game.getDebugId)
        assert(not ok and tostring(message) == "The current thread cannot call 'GetDebugId' (lacking capability Plugin)")

        setthreadidentity(6)
        ok, message = pcall(Instance.new, 'Player')
        assert(not ok and string.find(tostring(message), 'lacking capability WritePlayer', 1, true))

        setthreadidentity(8)
        local player = Instance.new('Player')
        assert(player:IsA('Player') and player.ClassName == 'Player')
        assert(player.UserId == 0 and player.GameplayPaused == false and player.Parent == nil)

        setthreadidentity(2)
        ok, message = pcall(function() player.GameplayPaused = true end)
        assert(not ok and string.find(tostring(message), 'lacking capability RobloxScript', 1, true))
        assert(player.GameplayPaused == false)

        setthreadidentity(8)
        task.spawn(function()
            child_identity = getthreadidentity()
            child_player_class = Instance.new('Player').ClassName
        end)
    "#).into_function().unwrap();
    let root = super::scheduler::enqueue_with_policy(
        &lua,
        script,
        MultiValue::new(),
        super::scheduler::TaskPolicy::default(),
    )
    .unwrap();
    for _ in 0..8 {
        let report =
            super::scheduler::step(&lua, &scheduler, Instant::now(), Duration::from_millis(20));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
    assert!(matches!(
        super::scheduler::take_outcome(&scheduler, &root),
        Some(super::scheduler::TaskOutcome::Completed(_))
    ));
    assert_eq!(lua.globals().get::<i64>("child_identity").unwrap(), 8);
    assert_eq!(
        lua.globals().get::<String>("child_player_class").unwrap(),
        "Player"
    );
}

#[test]
fn property_default_methods_reset_only_known_writable_values_and_get_actor_walks_ancestors() {
    let snapshot = json!({"version":1,"sequence":1,"services":{"Workspace":"ws"},"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{}},
        {"id":"actor","class_name":"Actor","name":"Actor","parent":"ws","properties":{}},
        {"id":"part","class_name":"Part","name":"Part","parent":"actor","properties":{"Anchored":false}}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    let result: bool = lua
        .load(
            r#"
        local p=workspace:FindFirstChild("Actor"):FindFirstChild("Part")
        assert(p:GetActor().Name=="Actor")
        assert(not p:IsPropertyModified("Anchored"))
        p.Anchored=true
        assert(p:IsPropertyModified("Anchored"))
        p:ResetPropertyToDefault("Anchored")
        assert(p.Anchored==false and not p:IsPropertyModified("Anchored"))
        p.Name="Changed"
        assert(p:IsPropertyModified("Name"))
        p:ResetPropertyToDefault("Name")
        assert(p.Name=="Part" and not p:IsPropertyModified("Name"))
        return true
    "#,
        )
        .eval()
        .unwrap();
    assert!(result);
}

#[test]
fn client_property_origin_reports_received_local_and_unknown_snapshot_state() {
    let world = fixture();
    let lua = Lua::new();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    lua.globals()
        .set("part", instance(&lua, &world, "p").unwrap())
        .unwrap();
    let origins: (String, String, String) = lua
        .load(
            r#"
        local received=client.propertyOrigin(part,"Anchored")
        part.Anchored=true
        return received,client.propertyOrigin(part,"Anchored"),client.propertyOrigin(part,"Color")
    "#,
        )
        .eval()
        .unwrap();
    assert_eq!(
        origins,
        ("received".into(), "local".into(), "unavailable".into())
    );
}

#[test]
fn engine_global_singletons_are_stable_local_nodes_without_create_mutations() {
    let world = fixture();
    let lua = Lua::new();
    super::world::install(&lua, &world).unwrap();
    let mutation_count = world
        .borrow()
        .effects
        .get("mutations")
        .and_then(Json::as_array)
        .map_or(0, Vec::len);
    let settings = super::world::ensure_engine_global_node(&lua, &world, "GlobalSettings").unwrap();
    let settings_id = instance_id(&settings).unwrap();
    let again = super::world::ensure_engine_global_node(&lua, &world, "GlobalSettings").unwrap();
    assert_eq!(instance_id(&again).as_deref(), Some(settings_id.as_str()));
    let plugin = super::world::ensure_engine_global_node(&lua, &world, "PluginManager").unwrap();
    lua.globals().set("settings", settings).unwrap();
    lua.globals().set("plugin", plugin).unwrap();
    let ancestry: bool = lua.load("return settings:IsA('GenericSettings') and settings:IsA('ServiceProvider') and plugin:IsA('Instance')").eval().unwrap();
    assert!(ancestry);
    assert_eq!(
        world
            .borrow()
            .effects
            .get("mutations")
            .and_then(Json::as_array)
            .map_or(0, Vec::len),
        mutation_count
    );
    assert!(!world.borrow().services.contains_key("PluginManager"));

    world
        .borrow_mut()
        .nodes
        .get_mut(&settings_id)
        .unwrap()
        .destroyed = true;
    let recreated =
        super::world::ensure_engine_global_node(&lua, &world, "GlobalSettings").unwrap();
    assert_eq!(
        instance_id(&recreated).as_deref(),
        Some(settings_id.as_str())
    );
    assert!(!world.borrow().nodes[&settings_id].destroyed);
    assert_eq!(
        world
            .borrow()
            .effects
            .get("mutations")
            .and_then(Json::as_array)
            .map_or(0, Vec::len),
        mutation_count
    );
}

#[test]
fn instance_handle_constructor_null_get_identity_and_lazy_service_lookup() {
    let world = fixture();
    let lua = Lua::new();
    super::world::install(&lua, &world).unwrap();
    lua.globals()
        .set("part", instance(&lua, &world, "p").unwrap())
        .unwrap();
    let encoded_null = super::values::to_json(
        &lua,
        &super::world::value_from_json(&lua, &world, &json!({"$instance_handle":null})).unwrap(),
    )
    .unwrap();
    assert_eq!(encoded_null, json!({"$instance_handle":null}));
    let result: bool = lua
        .load(
            r#"
        local first=InstanceHandle.new(part)
        local second=InstanceHandle.new(part)
        assert(first==second and first:Get()==part)
        local null=InstanceHandle.new()
        assert(null:Get()==nil and tostring(null)=="nil")
        assert(null==InstanceHandle.new(nil))
        assert(first.Get(null)==nil and null.Get(first)==part)
        assert(first.Wait(null,0.01)==nil and null.Wait(first,0.01)==part)
        assert(not pcall(function() first:Wait(0) end))
        assert(not pcall(function() null:Wait(-1) end))
        assert(game:GetService("UserInputService")==game:FindService("UserInputService"))
        assert(game:service("CoreGui")==game:GetService("CoreGui"))
        local panel=Instance.new("ScreenGui")
        panel.Parent=game:service("CoreGui")
        assert(panel.Parent==game:GetService("CoreGui"))
        panel:Destroy()
        assert(game:FindService("PathfindingService")==nil)
        local path=game:GetService("PathfindingService")
        assert(path==game:GetService("PathfindingService"))
        assert(not pcall(function() workspace:GetService("RunService") end))
        assert(not pcall(function() workspace:service("RunService") end))
        assert(not pcall(function() game:service("NotARealService") end))
        assert(not pcall(function() game:GetService("NotARealService") end))
        return true
    "#,
        )
        .eval()
        .unwrap();
    assert!(result);
}

#[test]
fn instance_handle_wait_resolves_after_received_node_delta() {
    use std::time::{Duration, Instant};
    let world = fixture();
    let lua = Lua::new();
    let scheduler = Rc::new(RefCell::new(super::scheduler::Scheduler::default()));
    super::scheduler::install(&lua, &scheduler).unwrap();
    super::world::install(&lua, &world).unwrap();
    let handle =
        super::world::value_from_json(&lua, &world, &json!({"$instance_handle":"future-node"}))
            .unwrap();
    let function: mlua::Function = lua
        .load("return function(handle) local node=handle:Wait(); return node and node.Name end")
        .eval()
        .unwrap();
    let thread = super::scheduler::enqueue_with_policy(
        &lua,
        function,
        mlua::MultiValue::from_vec(vec![handle]),
        super::scheduler::TaskPolicy::default(),
    )
    .unwrap();
    let report = super::scheduler::step(&lua, &scheduler, Instant::now(), Duration::from_secs(1));
    assert!(
        report.errors.is_empty(),
        "initial Wait step errors: {:?}",
        report.errors
    );
    assert!(super::scheduler::is_parked(&scheduler, &thread));

    world.borrow_mut().apply_delta(&json!({"version":1,"delta":true,"sequence":4,"actions":[{
        "sequence":4,"kind":"create","node":{"id":"future-node","class_name":"Folder","name":"Arrived","parent":"ws","properties":{}}
    }]}), None).unwrap();
    super::world::resolve_instance_handle_waiters(&lua, &world).unwrap();
    let report = super::scheduler::step(&lua, &scheduler, Instant::now(), Duration::from_secs(1));
    assert!(
        report.errors.is_empty(),
        "resolved Wait step errors: {:?}",
        report.errors
    );
    match super::scheduler::take_outcome(&scheduler, &thread).unwrap() {
        super::scheduler::TaskOutcome::Completed(values) => assert_eq!(
            values.front(),
            Some(&Value::String(lua.create_string("Arrived").unwrap()))
        ),
        other => panic!("expected resolved handle result, got {other:?}"),
    }
}

#[test]
fn instance_handle_wait_is_scoped_to_its_world() {
    use std::time::{Duration, Instant};
    let first_world = fixture();
    let second_world = fixture();
    let lua = Lua::new();
    let scheduler = Rc::new(RefCell::new(super::scheduler::Scheduler::default()));
    super::scheduler::install(&lua, &scheduler).unwrap();
    super::world::install(&lua, &first_world).unwrap();
    let handle =
        super::world::value_from_json(&lua, &first_world, &json!({"$instance_handle":"same-id"}))
            .unwrap();
    let function: mlua::Function = lua
        .load("return function(handle) return handle:Wait() end")
        .eval()
        .unwrap();
    let thread = super::scheduler::enqueue_with_policy(
        &lua,
        function,
        MultiValue::from_vec(vec![handle]),
        super::scheduler::TaskPolicy::default(),
    )
    .unwrap();
    let report = super::scheduler::step(&lua, &scheduler, Instant::now(), Duration::from_secs(1));
    assert!(
        report.errors.is_empty(),
        "initial Wait step errors: {:?}",
        report.errors
    );
    assert!(super::scheduler::is_parked(&scheduler, &thread));

    second_world.borrow_mut().apply_delta(&json!({"version":1,"delta":true,"sequence":4,"actions":[{
        "sequence":4,"kind":"create","node":{"id":"same-id","class_name":"Folder","name":"Wrong world","parent":"ws","properties":{}}
    }]}), None).unwrap();
    super::world::resolve_instance_handle_waiters(&lua, &second_world).unwrap();
    assert!(super::scheduler::is_parked(&scheduler, &thread));

    first_world.borrow_mut().apply_delta(&json!({"version":1,"delta":true,"sequence":4,"actions":[{
        "sequence":4,"kind":"create","node":{"id":"same-id","class_name":"Folder","name":"Right world","parent":"ws","properties":{}}
    }]}), None).unwrap();
    super::world::resolve_instance_handle_waiters(&lua, &first_world).unwrap();
    let report = super::scheduler::step(&lua, &scheduler, Instant::now(), Duration::from_secs(1));
    assert!(
        report.errors.is_empty(),
        "resolved Wait step errors: {:?}",
        report.errors
    );
    match super::scheduler::take_outcome(&scheduler, &thread).unwrap() {
        super::scheduler::TaskOutcome::Completed(values) => {
            let Value::UserData(node) = values.front().unwrap() else {
                panic!("expected resolved instance")
            };
            assert_eq!(
                instance_id(&Value::UserData(node.clone())).as_deref(),
                Some("same-id")
            );
            assert_eq!(first_world.borrow().nodes["same-id"].name, "Right world");
        }
        other => panic!("expected resolved handle result, got {other:?}"),
    }
}

#[test]
fn user_settings_service_provider_returns_user_game_settings() {
    let world = fixture();
    let lua = Lua::new();
    super::world::install(&lua, &world).unwrap();
    super::services::install(&lua, &world).unwrap();
    let result: bool = lua
        .load(
            r#"
        local settings=UserSettings()
        local first=settings:GetService("UserGameSettings")
        local second=settings:FindService("UserGameSettings")
        assert(first==second and first.ClassName=="UserGameSettings")
        assert(settings:FindService("MissingSettingsService")==nil)
        assert(not pcall(function() settings:GetService("MissingSettingsService") end))
        return true
    "#,
        )
        .eval()
        .unwrap();
    assert!(result);
}

#[test]
fn clear_all_children_destroys_subtrees_but_keeps_the_container_usable() {
    use std::time::{Duration, Instant};
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    lua.load(r#"
        container=Instance.new('Folder',workspace)
        first=Instance.new('Folder',container); first.Name='first'
        nested=Instance.new('Part',first); nested.Name='nested'
        second=Instance.new('Part',container); second.Name='second'
        destroyed=0; removed={}; added=0
        container.Destroying:Connect(function() error('container destroyed') end)
        keep=container.ChildAdded:Connect(function() added+=1 end)
        workspace.DescendantRemoving:Connect(function(item) table.insert(removed,item.Name) end)
        for _,item in ipairs({first,nested,second}) do item.Destroying:Connect(function() destroyed+=1 end) end
        container:ClearAllChildren()
    "#).exec().unwrap();
    let report = super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    // Roblox (checked) clears the last child first.
    lua.load("assert(destroyed==3 and table.concat(removed,',')=='second,first,nested'); assert(container.Parent==workspace and #container:GetChildren()==0 and keep.Connected); for _,item in ipairs({first,nested,second}) do assert(item.Parent==nil and not pcall(function() item.Parent=container end) and pcall(function() item.Parent=nil end)) end; container:ClearAllChildren(); fresh=Instance.new('Part',container)").exec().unwrap();
    assert!(
        super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100))
            .errors
            .is_empty()
    );
    lua.load("assert(added==1 and #container:GetChildren()==1)")
        .exec()
        .unwrap();
}

#[test]
fn cancelled_child_waits_release_capacity_and_never_resume_when_the_child_arrives() {
    use std::time::{Duration, Instant};
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::world::install(&lua, &world).unwrap();
    lua.load("resumed=0; function start() thread=task.spawn(function() workspace:WaitForChild('future'); resumed+=1 end) end; function stop() task.cancel(thread) end").exec().unwrap();
    let start: mlua::Function = lua.globals().get("start").unwrap();
    let stop: mlua::Function = lua.globals().get("stop").unwrap();
    for _ in 0..2050 {
        start.call::<()>(()).unwrap();
        let report =
            super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        stop.call::<()>(()).unwrap();
    }
    start.call::<()>(()).unwrap();
    super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    super::world::apply_delta_with_lua(&lua,&world,&json!({"version":1,"delta":true,"sequence":4,"actions":[
        {"kind":"create","sequence":4,"node":{"id":"future","class_name":"Folder","name":"future","parent":"ws"}}
    ]}),None).unwrap();
    let report = super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(lua.globals().get::<i64>("resumed").unwrap(), 1);
}

#[test]
fn wait_for_child_case_aliases_work_through_namecall_and_indexed_calls() {
    use std::time::{Duration, Instant};

    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::signals::install(&lua, &world).unwrap();
    super::closures::install(&lua).unwrap();
    super::world::install(&lua, &world).unwrap();

    lua.load(r#"
        local previous
        previous = hookmetamethod(workspace, "__namecall", function(self, ...)
            if getnamecallmethod() == "waitForChild" then namecall_alias_seen = true end
            return previous(self, ...)
        end)
        task.spawn(function()
            namecall_child = workspace:waitForChild("future-namecall")
        end)
        task.spawn(function()
            local wait_for_child = workspace.waitForChild
            indexed_child = wait_for_child(workspace, "future-indexed")
        end)
        task.spawn(function()
            uppercase_child = workspace:WaitForChild("future-uppercase")
        end)
    "#).exec().unwrap();

    let waiting = super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(waiting.errors.is_empty(), "{:?}", waiting.errors);
    assert_eq!(super::scheduler::snapshot(&sched).waiting, 3);

    lua.load(r#"
        for _, name in ipairs({"future-namecall", "future-indexed", "future-uppercase"}) do
            local child = Instance.new("Folder", workspace)
            child.Name = name
        end
    "#).exec().unwrap();
    let resumed = super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(resumed.errors.is_empty(), "{:?}", resumed.errors);
    let result: bool = lua.load(r#"
        return namecall_alias_seen
            and namecall_child.Name == "future-namecall"
            and indexed_child.Name == "future-indexed"
            and uppercase_child.Name == "future-uppercase"
    "#).eval().unwrap();
    assert!(result);
}

#[test]
fn cancelled_instance_handle_timeout_cannot_restart_its_coroutine() {
    use std::time::{Duration, Instant};
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::world::install(&lua, &world).unwrap();
    let handle =
        super::world::value_from_json(&lua, &world, &json!({"$instance_handle":"future"})).unwrap();
    lua.globals().set("handle", handle).unwrap();
    lua.load("resumed=false; thread=task.spawn(function() handle:Wait(0.01); resumed=true end)")
        .exec()
        .unwrap();
    super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    lua.load("task.cancel(thread)").exec().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let report = super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(!lua.globals().get::<bool>("resumed").unwrap());
}

#[test]
fn frame_releases_cancelled_child_wait_timer_without_world_changes() {
    use std::time::{Duration, Instant};
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::world::install(&lua, &world).unwrap();
    lua.load("resumed=false; thread=task.spawn(function() workspace:WaitForChild('future',60); resumed=true end)")
        .exec().unwrap();
    let report = super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    lua.load("task.cancel(thread)").exec().unwrap();
    assert_eq!(super::scheduler::snapshot(&sched).active_tasks, 1);
    let report = super::frame_phases::step(
        &lua,
        &world,
        &sched,
        Instant::now(),
        1.0 / 60.0,
        Duration::from_millis(100),
    )
    .unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(super::scheduler::snapshot(&sched).active_tasks, 0);
    assert!(!lua.globals().get::<bool>("resumed").unwrap());
}

#[test]
fn local_part_mass_defaults_are_typed_modifiable_and_resettable() {
    let world = fixture();
    let lua = Lua::new();
    super::enums::install(&lua).unwrap();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    let result: bool = lua
        .load(
            r#"
        local part=Instance.new("Part")
        assert(typeof(part.Shape)=="EnumItem" and part.Shape==Enum.PartType.Block)
        assert(typeof(part.Material)=="EnumItem" and part.Material==Enum.Material.Plastic)
        assert(not part:IsPropertyModified("Shape"))
        assert(not part:IsPropertyModified("Material"))

        part.Shape=Enum.PartType.Ball
        part.Material=Enum.Material.Metal
        assert(part:IsPropertyModified("Shape"))
        assert(part:IsPropertyModified("Material"))
        part:ResetPropertyToDefault("Shape")
        part:ResetPropertyToDefault("Material")
        assert(part.Shape==Enum.PartType.Block and not part:IsPropertyModified("Shape"))
        assert(part.Material==Enum.Material.Plastic and not part:IsPropertyModified("Material"))
        return true
    "#,
        )
        .eval()
        .unwrap();
    assert!(result);

    // This is received state, so an omitted wire value stays unavailable.
    assert!(get_property(&world, "p", "Shape")
        .unwrap_err()
        .to_string()
        .contains("unavailable in snapshot"));
    assert!(get_property(&world, "p", "Material")
        .unwrap_err()
        .to_string()
        .contains("unavailable in snapshot"));
}

#[test]
fn input_binding_client_defaults_resolve_without_replicated_values() {
    let lua = Lua::new();
    let world = fixture();
    super::world::install(&lua, &world).unwrap();
    let binding = crate::rust_host::world::create_instance(&lua, &world, "InputBinding", None).unwrap();
    let id = crate::rust_host::world::instance_id(&binding).unwrap();
    let scale = crate::rust_host::world::get_property(&world, &id, "Vector2Scale").unwrap();
    assert_eq!(scale["$vector2"][0], 1.0);
    let threshold = crate::rust_host::world::get_property(&world, &id, "PressedThreshold").unwrap();
    assert_eq!(threshold.as_f64(), Some(0.5));
}

#[test]
fn wire_enum_integers_decode_to_enum_items() {
    let snapshot = json!({"version":1,"sequence":1,"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"b","class_name":"InputBinding","name":"B","parent":"game","server_owned":true,
         "properties":{"KeyCode":1005}}
    ],"class_property_types":{"InputBinding":{"KeyCode":18}}});
    let world: WorldRef = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let value = get_property(&world, "b", "KeyCode").unwrap();
    assert_eq!(value.get("$enum").and_then(|v| v.get("type")).and_then(Json::as_str), Some("KeyCode"));
    assert_eq!(value.get("$enum").and_then(|v| v.get("name")).and_then(Json::as_str), Some("ButtonL1"));
}

#[test]
fn untimed_wait_for_child_warns_once_after_five_seconds() {
    use std::time::{Duration, Instant};
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::integrity::install(&lua).unwrap();
    super::source_helpers::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    lua.load(r#"
        done = {}
        task.spawn(function() done.late = workspace:WaitForChild("Late") ~= nil end)
        task.spawn(function() done.timed = workspace:WaitForChild("Timed", 60) end)
        task.spawn(function() done.part = workspace.Part:WaitForChild("Inner") ~= nil end)
    "#).exec().unwrap();
    let warnings = |lua: &Lua| -> Vec<String> {
        super::source_helpers::drain_console(lua)
            .into_iter()
            .filter(|(kind, _)| kind == "warn")
            .map(|(_, text)| text)
            .collect()
    };
    super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    super::world::resolve_instance_handle_waiters(&lua, &world).unwrap();
    assert!(warnings(&lua).is_empty());

    // The Inner child arrives before the deadline and never warns.
    super::world::apply_delta_with_lua(&lua, &world, &json!({"version":1,"delta":true,"sequence":4,"actions":[
        {"kind":"create","sequence":4,"node":{"id":"inner","class_name":"Folder","name":"Inner","parent":"p"}}
    ]}), None).unwrap();
    super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert_eq!(lua.load("return done.part").eval::<bool>().unwrap(), true);

    super::world::age_instance_waits(&lua, Duration::from_secs(6));
    super::world::resolve_instance_handle_waiters(&lua, &world).unwrap();
    assert_eq!(
        warnings(&lua),
        [r#"Infinite yield possible on 'Workspace:WaitForChild("Late")'"#]
    );
    // Once per wait, and the wait keeps waiting.
    super::world::age_instance_waits(&lua, Duration::from_secs(60));
    super::world::resolve_instance_handle_waiters(&lua, &world).unwrap();
    assert!(warnings(&lua).is_empty());

    super::world::apply_delta_with_lua(&lua, &world, &json!({"version":1,"delta":true,"sequence":5,"actions":[
        {"kind":"create","sequence":5,"node":{"id":"late","class_name":"Folder","name":"Late","parent":"ws"}}
    ]}), None).unwrap();
    super::scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert_eq!(lua.load("return done.late").eval::<bool>().unwrap(), true);
}

#[test]
fn class_chain_cache_preserves_schema_hierarchy_static_slices_and_unknown_fallbacks() {
    let first_part = super::world::class_chain("Part");
    let second_part = super::world::class_chain("Part");
    assert_eq!(
        first_part.as_ptr(),
        second_part.as_ptr(),
        "known schema classes must borrow cached static slices without reallocating"
    );
    let part_names: Vec<&str> = first_part.iter().map(String::as_str).collect();
    assert_eq!(part_names.first().copied(), Some("Part"));
    assert_eq!(part_names.last().copied(), Some("Object"));
    assert!(part_names.contains(&"FormFactorPart"));
    assert!(part_names.contains(&"BasePart"));
    assert!(part_names.contains(&"PVInstance"));
    assert!(part_names.contains(&"Instance"));

    for class in [
        "MeshPart",
        "WedgePart",
        "TextButton",
        "Model",
        "Workspace",
        "DataModel",
        "Player",
        "Humanoid",
        "Camera",
        "Attachment",
        "GlobalSettings",
        "PluginManager",
        "Instance",
        "Object",
        "",
    ] {
        let a = super::world::class_chain(class);
        let b = super::world::class_chain(class);
        assert_eq!(a.as_ptr(), b.as_ptr(), "static cache miss for {class:?}");
        assert_eq!(a.first().map(String::as_str), Some(class));
        assert!(
            a.iter().any(|c| c == "Instance"),
            "missing Instance ancestor for {class:?}"
        );
    }

    let instance_raw = super::world::class_chain("Instance");
    let instance_chain: Vec<&str> = instance_raw.iter().map(String::as_str).collect();
    assert_eq!(instance_chain, vec!["Instance", "Object"]);

    let settings_raw = super::world::class_chain("GlobalSettings");
    let settings_chain: Vec<&str> = settings_raw.iter().map(String::as_str).collect();
    assert_eq!(
        settings_chain,
        vec![
            "GlobalSettings",
            "GenericSettings",
            "ServiceProvider",
            "Instance",
            "Object"
        ]
    );

    let custom = super::world::class_chain("CustomSyntheticClass");
    let custom_slice: Vec<&str> = custom.iter().map(String::as_str).collect();
    assert_eq!(custom_slice, vec!["CustomSyntheticClass", "Instance"]);
    let custom_owned: Vec<String> = custom.into_iter().collect();
    assert_eq!(
        custom_owned,
        vec!["CustomSyntheticClass".to_owned(), "Instance".to_owned()]
    );
}

#[test]
fn method_and_hook_dispatch_borrows_keys_and_preserves_hierarchy_precedence() {
    use super::world::{
        register_getter, register_keyed_getter, register_keyed_setter, register_method_closure,
        register_setter,
    };

    let snapshot = json!({"version":1,"sequence":1,"services":{"Workspace":"ws"},"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{}},
        {"id":"model","class_name":"Model","name":"Rig","parent":"ws","properties":{}},
        {"id":"part","class_name":"Part","name":"Block","parent":"model","properties":{"Anchored":false}},
        {"id":"folder","class_name":"Folder","name":"Bag","parent":"ws","properties":{}}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));

    register_method_closure(&world, "Instance", "Tier", |lua, _, _, _| {
        Ok(MultiValue::from_vec(vec![Value::String(
            lua.create_string("Instance")?,
        )]))
    });
    register_method_closure(&world, "PVInstance", "Tier", |lua, _, _, _| {
        Ok(MultiValue::from_vec(vec![Value::String(
            lua.create_string("PVInstance")?,
        )]))
    });
    register_method_closure(&world, "BasePart", "Tier", |lua, _, _, _| {
        Ok(MultiValue::from_vec(vec![Value::String(
            lua.create_string("BasePart")?,
        )]))
    });
    register_method_closure(&world, "BasePart", "BaseOnly", |_, _, id, mut args| {
        let n = match args.pop_front() {
            Some(Value::Integer(i)) => i,
            Some(Value::Number(f)) => f as i64,
            _ => 0,
        };
        Ok(MultiValue::from_vec(vec![Value::Integer(
            n + id.len() as i64,
        )]))
    });

    // Borrowed (&str, &str) lookup must resolve directly without allocating MethodKey.
    assert!(world.borrow().methods.get(&("BasePart", "BaseOnly")).is_some());
    assert!(world.borrow().methods.get(&("Part", "BaseOnly")).is_none());

    // Exercise 1, 2, and 3+ hook list variants with fallthrough order.
    fn miss_getter(_: &Lua, _: &WorldRef, _: &str) -> mlua::Result<Option<Value>> {
        Ok(None)
    }
    fn part_only_getter(_: &Lua, ctx: &WorldRef, id: &str) -> mlua::Result<Option<Value>> {
        Ok((ctx.borrow().nodes.class_name(id) == Some("Part")).then_some(Value::Integer(77)))
    }
    fn fallback_getter(_: &Lua, _: &WorldRef, _: &str) -> mlua::Result<Option<Value>> {
        Ok(Some(Value::Integer(11)))
    }
    register_getter(&world, "SyntheticScore", miss_getter);
    register_getter(&world, "SyntheticScore", part_only_getter);
    register_getter(&world, "SyntheticScore", fallback_getter);

    fn keyed_miss(_: &Lua, _: &WorldRef, _: &str, _: &str) -> mlua::Result<Option<Value>> {
        Ok(None)
    }
    fn keyed_hit(lua: &Lua, _: &WorldRef, id: &str, key: &str) -> mlua::Result<Option<Value>> {
        Ok(Some(Value::String(
            lua.create_string(format!("{id}:{key}"))?,
        )))
    }
    register_keyed_getter(&world, "KeyedProbe", keyed_miss);
    register_keyed_getter(&world, "KeyedProbe", keyed_hit);

    fn setter_miss(_: &Lua, _: &WorldRef, _: &str, _: Value) -> mlua::Result<bool> {
        Ok(false)
    }
    fn setter_part_only(lua: &Lua, ctx: &WorldRef, id: &str, v: Value) -> mlua::Result<bool> {
        if ctx.borrow().nodes.class_name(id) != Some("Part") {
            return Ok(false);
        }
        let json = super::values::to_json(lua, &v)?;
        super::world::set_engine_property(ctx, id, "HookStored", json, None)?;
        Ok(true)
    }
    register_setter(&world, "HookProp", setter_miss);
    register_setter(&world, "HookProp", setter_part_only);
    register_setter(&world, "HookProp", setter_miss);

    fn keyed_setter_hit(
        lua: &Lua,
        ctx: &WorldRef,
        id: &str,
        key: &str,
        v: Value,
    ) -> mlua::Result<bool> {
        let json = super::values::to_json(lua, &v)?;
        super::world::set_engine_property(ctx, id, key, json, None)?;
        Ok(true)
    }
    register_keyed_setter(&world, "KeyedWrite", keyed_setter_hit);

    let lua = Lua::new();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    lua.load(
        r#"
        local model = workspace.Rig
        local part = model.Block
        local folder = workspace.Bag
        assert(part:Tier() == "BasePart")
        assert(model:Tier() == "PVInstance")
        assert(folder:Tier() == "Instance")
        assert(part:BaseOnly(10) == 14)
        assert(not pcall(function() return part.BaseOnly(folder, 10) end))
        assert(game.workspace == workspace)
        assert(part:IsA("BasePart") and model:IsA("PVInstance") and not folder:IsA("PVInstance"))
        assert(workspace:FindFirstChildWhichIsA("BasePart", true) == part)
        assert(part:FindFirstAncestorWhichIsA("Model") == model)
        assert(part.SyntheticScore == 77 and folder.SyntheticScore == 11)
        assert(part.KeyedProbe == "part:KeyedProbe")
        part.HookProp = 123
        part.KeyedWrite = "ok"
    "#,
    )
    .exec()
    .unwrap();
    assert_eq!(
        get_property(&world, "part", "HookStored").unwrap().as_f64(),
        Some(123.0)
    );
    assert_eq!(get_property(&world, "part", "KeyedWrite").unwrap(), json!("ok"));
}

#[test]
fn node_data_compacts_to_none_on_clear_and_shrinks_when_local_revision_is_active() {
    use crate::{engine_world_projection::ProjectionContext, engine_world_view::SharedWorldView};
    use rove_client_core::{schema::Schema, world::WorldStore};
    use std::collections::HashMap;

    // 1. Received node with attributes and tags drops Box<NodeData> back to None once cleared.
    let snapshot = json!({"version":1,"sequence":1,"services":{"Workspace":"ws"},"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{}},
        {"id":"fresh","class_name":"Folder","name":"Fresh","parent":"ws",
         "attributes":{},"attributes_known":true,"collection_tags":[],"collection_tags_known":true},
        {"id":"item","class_name":"Folder","name":"Item","parent":"ws",
         "attributes":{"temp":1},"attributes_known":true,
         "collection_tags":["alpha","beta"],"collection_tags_known":true}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    assert!(world.borrow().nodes["item"].data.is_some());

    world
        .borrow_mut()
        .apply_delta(
            &json!({"version":1,"delta":true,"sequence":3,"actions":[
                {"kind":"attribute","sequence":2,"id":"item","attribute_update":{"name":"temp","known":false}},
                {"kind":"set_tags","sequence":3,"id":"item","tags":[]}
            ]}),
            None,
        )
        .unwrap();
    assert!(
        world.borrow().nodes["item"].data.is_none(),
        "clearing the last attribute and tags at local_revision == 0 must free Box<NodeData>"
    );

    // 2. Engine override on a projected node frees Box<NodeData> back to None when superseded.
    let mut store = WorldStore::from_snapshot(&json!({"version":1,"sequence":1,"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{}},
        {"id":"player","class_name":"Player","name":"Local","parent":"game","properties":{}},
        {"id":"part","class_name":"Part","name":"Part","parent":"ws","properties":{"Anchored":false}}
    ]}))
    .unwrap();
    let schema = Schema {
        version: 3,
        flags: 0,
        enums: vec![],
        classes: vec![],
        properties: vec![],
        events: vec![],
        strings: vec![],
        names: vec![],
        lr_types: vec![],
        parent_property_id: 0,
        decoded_bytes: 0,
    };
    let projection = ProjectionContext::new(&schema, HashMap::new()).unwrap();
    let view = SharedWorldView::projected(store.view(), projection.clone());
    let projected_world = Rc::new(RefCell::new(
        World::from_snapshot(
            &json!({"version":1,"sequence":1,"services":{"Workspace":"ws"},"nodes":[]}),
            Some(&view),
        )
        .unwrap(),
    ));
    assert!(projected_world.borrow().nodes.peek("ws").is_none());
    assert!(projected_world.borrow().nodes.peek("player").is_none());
    assert!(projected_world.borrow().nodes.peek("part").is_none());

    // A delta with local_player + services retention must NOT materialize Player or Workspace stubs.
    let metadata_delta = json!({"version":1,"delta":true,"sequence":2,"local_player":"player","actions":[]});
    store.apply_delta(&metadata_delta).unwrap();
    let view2 = SharedWorldView::projected(store.view(), projection.clone());
    projected_world
        .borrow_mut()
        .apply_delta(&metadata_delta, Some(&view2))
        .unwrap();
    assert!(
        projected_world.borrow().nodes.peek("player").is_none(),
        "local_player validation must not materialize a live Player stub"
    );
    assert!(
        projected_world.borrow().nodes.peek("ws").is_none(),
        "services.retain must not materialize live service stubs"
    );

    super::world::set_engine_property(&projected_world, "part", "Anchored", json!(true), None)
        .unwrap();
    assert!(projected_world.borrow().nodes["part"].data.is_some());
    assert_eq!(projected_world.borrow().nodes["part"].local_revision, 0);

    let set_delta = json!({"version":1,"delta":true,"sequence":3,"actions":[
        {"kind":"set","sequence":3,"id":"part","fields":{"Anchored":true}}
    ]});
    store.apply_delta(&set_delta).unwrap();
    let view3 = SharedWorldView::projected(store.view(), projection);
    projected_world
        .borrow_mut()
        .apply_delta(&set_delta, Some(&view3))
        .unwrap();
    assert!(
        projected_world.borrow().nodes["part"].data.is_none(),
        "superseding the only local_revision == 0 override on a projected node must drop Box<NodeData>"
    );
    assert_eq!(
        super::world::get_property_revision(&projected_world, "part", "Anchored"),
        Some(3)
    );

    // 3. Script SetAttribute(nil) and RemoveTag preserve local_revision > 0 while shrinking inner buffers,
    //    and no-op SetAttribute(nil) on an empty node does not allocate Box<NodeData>.
    let lua = Lua::new();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    super::services::install(&lua, &world).unwrap();

    assert_noop_set_attribute_nil_keeps_data_none(&lua, &world, "fresh");

    lua.load(
        r#"
        local fresh = workspace.Fresh
        for i = 1, 40 do
            fresh:SetAttribute("attr_" .. i, i)
            fresh:AddTag("tag_" .. i)
        end
        for i = 1, 40 do
            fresh:SetAttribute("attr_" .. i, nil)
            fresh:RemoveTag("tag_" .. i)
        end
    "#,
    )
    .exec()
    .unwrap();
    {
        let guard = world.borrow();
        let node = &guard.nodes["fresh"];
        assert!(
            node.local_revision > 0,
            "local_revision must stay positive for Actor journal fencing"
        );
        let data = node.data.as_ref().expect("NodeData retains local_revision");
        assert!(data.attributes.is_empty());
        assert!(data.collection_tags.is_empty());
        assert_eq!(data.collection_tags.capacity(), 0);
    }
}

fn assert_noop_set_attribute_nil_keeps_data_none(lua: &Lua, world: &WorldRef, id: &str) {
    assert!(world.borrow().nodes[id].data.is_none());
    lua.load("workspace.Fresh:SetAttribute('still_absent', nil)")
        .exec()
        .unwrap();
    assert!(
        world.borrow().nodes[id].data.is_none(),
        "no-op SetAttribute(nil) when attributes_known == true must not allocate Box<NodeData>"
    );
}

#[test]
fn property_reads_on_projected_records_do_not_expand_wrappers() {
    use crate::{engine_world_projection::ProjectionContext, engine_world_view::SharedWorldView};
    use rove_client_core::{schema::Schema, world::WorldStore};
    let mut nodes = vec![
        json!({"id":"game","class_name":"DataModel","name":"game"}),
        json!({"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game"}),
    ];
    for index in 0..200 {
        nodes.push(json!({"id":format!("p{index}"),"class_name":"Part","name":format!("P{index}"),"parent":"ws",
            "properties":{"Anchored":true,"Transparency":0.25,"Size":{"$vector3":[2,index,4]}}}));
    }
    let store = WorldStore::from_snapshot(&json!({"version":1,"sequence":1,"nodes":nodes})).unwrap();
    let schema = Schema { version: 3, flags: 0, enums: vec![], classes: vec![], properties: vec![], events: vec![],
        strings: vec![], names: vec![], lr_types: vec![], parent_property_id: 0, decoded_bytes: 0 };
    let view = SharedWorldView::projected(store.view(), ProjectionContext::new(&schema, Default::default()).unwrap());
    let world = Rc::new(RefCell::new(
        World::from_snapshot(&json!({"version":1,"sequence":1,"services":{"Workspace":"ws"},"nodes":[]}), Some(&view)).unwrap(),
    ));
    let lua = Lua::new();
    super::enums::install(&lua).unwrap();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    let before = world.borrow().nodes.materialized_count();
    let (sum, names, anchored): (f64, i64, bool) = lua.load(r#"
        local sum, names, anchored = 0, 0, true
        for _, part in workspace:GetChildren() do
            sum += part.Size.Y + part.Transparency
            names += #part.Name
            anchored = anchored and part.Anchored and part:IsA("BasePart") and part.Parent == workspace
        end
        return sum, names, anchored
    "#).eval().unwrap();
    assert_eq!(sum, (0..200).sum::<i32>() as f64 + 200.0 * 0.25);
    assert_eq!(names, (0..200).map(|i| format!("P{i}").len() as i64).sum::<i64>());
    assert!(anchored);
    let after = world.borrow().nodes.materialized_count();
    assert!(after <= before + 1, "property reads materialized {before} -> {after}");
    // A write still materializes exactly that node.
    lua.load("workspace.P7.Transparency = 0.5; assert(workspace.P7.Transparency == 0.5)").exec().unwrap();
    assert!(world.borrow().nodes.peek("p7").is_some());
}

#[test]
fn writes_on_received_records_keep_the_shared_record_plus_an_overlay() {
    use crate::{engine_world_projection::ProjectionContext, engine_world_view::SharedWorldView};
    use rove_client_core::{schema::Schema, world::WorldStore};
    let mut nodes = vec![
        json!({"id":"game","class_name":"DataModel","name":"game"}),
        json!({"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game"}),
    ];
    for index in 0..50 {
        nodes.push(json!({"id":format!("p{index}"),"class_name":"Part","name":format!("P{index}"),"parent":"ws",
            "properties":{"Anchored":true,"Transparency":0.25}}));
    }
    let store = WorldStore::from_snapshot(&json!({"version":1,"sequence":1,"nodes":nodes})).unwrap();
    let schema = Schema { version: 3, flags: 0, enums: vec![], classes: vec![], properties: vec![], events: vec![],
        strings: vec![], names: vec![], lr_types: vec![], parent_property_id: 0, decoded_bytes: 0 };
    let view = SharedWorldView::projected(store.view(), ProjectionContext::new(&schema, Default::default()).unwrap());
    let world = Rc::new(RefCell::new(
        World::from_snapshot(&json!({"version":1,"sequence":1,"services":{"Workspace":"ws"},"nodes":[]}), Some(&view)).unwrap(),
    ));
    let lua = Lua::new();
    super::enums::install(&lua).unwrap();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    super::numeric::install(&lua).unwrap();
    super::cframe::install(&lua).unwrap();
    super::movement::install(&lua, &world).unwrap();
    let materialized = world.borrow().nodes.materialized_count();
    assert!(!world.borrow().nodes.is_materialized("p3"), "parts start as shared records");
    // Write, read back, and write from a read: every part stays an overlay.
    let (sum, ok): (f64, i64) = lua.load(r#"
        local parts = workspace:GetChildren()
        for _, p in parts do p.Transparency = 0.5 end
        local sum, ok = 0, 0
        for _, p in parts do sum += p.Transparency end
        for _, p in parts do p.Transparency = p.Transparency + 0.25 end
        for _, p in parts do if p.Transparency == 0.75 and p.Anchored and p.Name ~= "" then ok += 1 end end
        return sum, ok
    "#).eval().unwrap();
    assert_eq!((sum, ok), (25.0, 50));
    {
        let w = world.borrow();
        assert_eq!(w.nodes.overlay_count(), 50);
        assert_eq!(w.nodes.materialized_count(), materialized + 50, "an overlay counts as local state");
        assert!(w.nodes.local_revision("p3").unwrap() > 0);
    }
    // Overlay reads give exactly what the expanded node gives.
    let probe = |w: &World| {
        (
            super::world::get_property_from_world(w, "p3", "Transparency").unwrap(),
            super::world::get_property_from_world(w, "p3", "Anchored").unwrap(),
            w.nodes.has_tag("p3", "probe"),
            w.nodes.attribute("p3", "Team"),
            w.nodes.local_revision("p3"),
            w.nodes.parent("p3"),
        )
    };
    let overlay = probe(&world.borrow());
    // A copy (as an Actor fork makes) writes its own overlay only.
    let mut copy = world.borrow().nodes.clone();
    copy.data_mut("p3").unwrap().local_overrides.insert("Transparency".into(), json!(1));
    assert_eq!(world.borrow().nodes.with_node("p3", |n| n.local_overrides["Transparency"].clone()), Some(json!(0.75)));
    drop(copy);
    // `peek` expands the overlay, keeping its data.
    assert_eq!(world.borrow().nodes.peek("p3").unwrap().local_overrides["Transparency"], json!(0.75));
    assert_eq!(world.borrow().nodes.overlay_count(), 49);
    assert_eq!(probe(&world.borrow()), overlay);
    // Moving parts (the CFrame pose path) keeps overlays too, and reads see
    // the move through every alias.
    let before = world.borrow().nodes.overlay_count();
    let moved: bool = lua.load(r#"
        local p = workspace.P5
        p.CFrame = CFrame.new(1, 2, 3)
        p.Position = Vector3.new(4, 5, 6)
        workspace.P6.CFrame = CFrame.new(7, 8, 9) * CFrame.Angles(0, math.rad(90), 0)
        local o = workspace.P6.Orientation
        return p.Position == Vector3.new(4, 5, 6) and p.CFrame.Position == Vector3.new(4, 5, 6)
            and workspace.P6.Position == Vector3.new(7, 8, 9) and math.abs(o.Y - 90) < 1e-4
    "#).eval().unwrap();
    assert!(moved);
    assert_eq!(world.borrow().nodes.overlay_count(), before, "moves must not expand overlays");
    // Header writes still expand the wrapper.
    lua.load(r#"workspace.P4.Name = "Renamed"; assert(workspace:FindFirstChild("Renamed"))"#).exec().unwrap();
    assert_eq!(world.borrow().nodes.overlay_count(), before - 1);
    assert_eq!(world.borrow().nodes.peek("p4").unwrap().local_overrides["Transparency"], json!(0.75));
}

#[test]
fn compact_create_rows_round_trip_constructor_defaults() {
    use super::property_map::PropertyMap;
    // Real catalog defaults for Part, with a changed, removed and added key.
    let mut full = PropertyMap::with_defaults(
        super::world::constructor_defaults_for_test("Part").expect("Part constructor defaults"),
    )
    .to_map();
    assert!(full.len() > 20, "Part should have many defaults");
    let removed = full.keys().next().unwrap().clone();
    full.remove(&removed);
    full.insert("Transparency".into(), json!(0.75));
    full.insert("LocalOnlyKey".into(), json!("x"));
    let map = PropertyMap::from_full(full.clone(), super::world::constructor_defaults_for_test("Part"));
    assert!(map.own().len() <= 2, "only changed values are stored: {:?}", map.own().keys().collect::<Vec<_>>());

    let mut row = json!({"kind":"create","node":{"id":"x","class_name":"Part","name":"Part"}});
    super::world::write_row_properties(row["node"].as_object_mut().unwrap(), &map);
    assert!(row["node"]["properties"].as_object().unwrap().len() <= 2);
    let node = row["node"].as_object().unwrap().clone();
    let rebuilt = super::world::create_row_properties(&node, "Part", node["properties"].as_object().unwrap());
    assert_eq!(rebuilt.to_map(), full);
    super::world::expand_create_row(&mut row);
    assert_eq!(row["node"]["properties"], Json::Object(full));
    assert!(row["node"].get("_constructor_defaults").is_none() && row["node"].get("_hidden_defaults").is_none());
}

#[test]
#[cfg(target_pointer_width = "64")]
fn node_data_fits_the_128_byte_allocation_class() {
    // Written received parts and local instances box one NodeData each; keep
    // it out of the 160-byte class (the maps' boxed-slice headers make room).
    assert!(std::mem::size_of::<super::world::NodeData>() <= 128, "{}", std::mem::size_of::<super::world::NodeData>());
}

#[test]
fn full_host_packed_part_reads_bypass_json_across_direct_and_deferred_hooks() {
    use crate::{engine_world_projection::ProjectionContext, engine_world_view::SharedWorldView};
    use rove_client_core::{
        schema::{ClassDesc, PropertyDesc, Schema},
        world::WorldStore,
    };

    let nodes = vec![
        json!({"id":"game","class_name":"DataModel","name":"game"}),
        json!({"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game"}),
        json!({
            "id":"p_cf",
            "class_name":"MeshPart",
            "name":"Mesh0",
            "parent":"ws",
            "properties":{
                "Anchored": true,
                "CanCollide": false,
                "Transparency": 0.375,
                "Reflectance": 2,
                "MeshId": "rbxassetid://987654321",
                "size": {"$vector3":[4.0, 2.5, 8.0]},
                "Color": {"$color3":[0.25, 0.5, 0.75]},
                "CFrame": {"$cframe":{"position":[12.5, -4.0, 33.25],"rotation":[1.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,1.0]}}
            }
        }),
        json!({
            "id":"p_pv",
            "class_name":"Part",
            "name":"PartPV",
            "parent":"ws",
            "properties":{
                "CFrame": {"position":[1.0, 2.0, 3.0],"rotation_id":2},
                "ReplicationPV": {"$cframe":{"position":[20.0, 30.0, 40.0],"rotation":[0.0,0.0,1.0,0.0,1.0,0.0,-1.0,0.0,0.0]}}
            },
            "property_revisions":{"CFrame":1,"ReplicationPV":3}
        }),
        json!({
            "id":"p_pos",
            "class_name":"Part",
            "name":"PartPos",
            "parent":"ws",
            "properties":{
                "Position": {"$vector3":[-7.0, 14.0, -21.0]}
            }
        }),
        json!({
            "id":"att",
            "class_name":"Attachment",
            "name":"Att",
            "parent":"p_cf",
            "properties":{
                "CFrame": {"$cframe":{"position":[1.0, 2.0, 3.0],"rotation":[1.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,1.0]}}
            }
        }),
    ];
    let store = WorldStore::from_snapshot(&json!({"version":1,"sequence":4,"nodes":nodes})).unwrap();
    let schema = Schema {
        version: 3,
        flags: 0,
        enums: vec![],
        classes: vec![ClassDesc {
            id: 0,
            name: "MeshPart".into(),
            properties: vec![0],
            events: vec![],
            isr_properties: vec![],
            unknown_u16: 0,
        }],
        properties: vec![PropertyDesc {
            id: 0,
            class: 0,
            name: "size".into(),
            type_id: 22,
            enum_id: None,
            lr_type: None,
        }],
        events: vec![],
        strings: vec![String::new()],
        names: vec![],
        lr_types: vec![],
        parent_property_id: 1,
        decoded_bytes: 0,
    };
    let view = SharedWorldView::projected(
        store.view(),
        ProjectionContext::new(&schema, Default::default()).unwrap(),
    );
    let world = Rc::new(RefCell::new(
        World::from_snapshot(
            &json!({"version":1,"sequence":4,"services":{"Workspace":"ws"},"nodes":[]}),
            Some(&view),
        )
        .unwrap(),
    ));
    let lua = Lua::new();
    super::enums::install(&lua).unwrap();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    super::numeric::install(&lua).unwrap();
    super::cframe::install(&lua).unwrap();
    super::movement::install(&lua, &world).unwrap();
    super::input::install(&lua, &world).unwrap();

    // Also install an unscoped keyed getter on Transparency that returns None,
    // exercising the DeferredHooks -> try_luau_property_from_stub fast path.
    fn passthrough_getter(
        _lua: &Lua,
        _ctx: &WorldRef,
        _id: &str,
        _key: &str,
    ) -> mlua::Result<Option<Value>> {
        Ok(None)
    }
    super::world::register_keyed_getter(&world, "Transparency", passthrough_getter);

    let before = world.borrow().nodes.materialized_count();
    lua.load(
        r#"
        local m = workspace.Mesh0
        assert(m.Anchored == true and m.CanCollide == false)
        assert(m.Transparency == 0.375 and m.Reflectance == 2)
        assert(m.MeshId == "rbxassetid://987654321")
        assert(m.Size == Vector3.new(4, 2.5, 8))
        assert(m.Color == Color3.new(0.25, 0.5, 0.75))
        assert(m.Position == Vector3.new(12.5, -4, 33.25))
        assert(m.CFrame.Position == Vector3.new(12.5, -4, 33.25))

        local pv = workspace.PartPV
        assert(pv.Position == Vector3.new(20, 30, 40))
        assert(pv.CFrame.Position == Vector3.new(20, 30, 40))
        assert(pv.CFrame.LookVector:FuzzyEq(Vector3.new(-1, 0, 0)))

        local pos = workspace.PartPos
        assert(pos.Position == Vector3.new(-7, 14, -21))

        -- Attachment class-scoped hook still computes WorldPosition properly.
        assert(m.Att.Position == Vector3.new(1, 2, 3))
        assert(m.Att.WorldPosition == Vector3.new(13.5, -2, 36.25))
    "#,
    )
    .exec()
    .unwrap();
    let after = world.borrow().nodes.materialized_count();
    assert_eq!(
        after, before,
        "packed part & attachment reads must keep stubs unmaterialized ({before} -> {after})"
    );
}

// Roblox creates these on the client the first time a script asks for them,
// even when the server never replicated them. LocalScripts commonly start with
// `local MarketplaceService = game:GetService("MarketplaceService")`.
#[test]
fn get_service_creates_common_client_services_on_demand() {
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    lua.load(r#"
        for _, name in {
            "MarketplaceService", "BadgeService", "GroupService", "SocialService", "PolicyService",
            "AvatarEditorService", "ExperienceNotificationService", "CaptureService", "HapticService",
            "GamepadService", "ProximityPromptService", "TextChatService", "Chat", "TeleportService",
            "VoiceChatService", "DataStoreService", "MemoryStoreService", "MessagingService",
            "AnalyticsService", "InsertService", "AssetService", "GeometryService", "ScriptContext",
            "StarterPlayer", "StarterGui", "StarterPack",
        } do
            assert(game:FindService(name) == nil or game:FindService(name).ClassName == name, name)
            local s = game:GetService(name)
            -- Roblox (checked) names a few services differently from their class.
            local expected_name = ({TeleportService = "Teleport Service", ScriptContext = "Script Context"})[name] or name
            assert(s ~= nil and s.ClassName == name and s.Name == expected_name, name .. " class")
            assert(s.Parent == game, name .. " parent")
            assert(game:GetService(name) == s, name .. " is one stable service")
            assert(game:FindService(name) == s, name .. " is findable once created")
        end
        -- Internal and Studio-only services stay unavailable to game scripts.
        assert(not pcall(function() return game:GetService("StudioService") end))
        assert(not pcall(function() return game:GetService("NotAService") end))
    "#).exec().unwrap();
}

// Objects a script creates with Instance.new start with Roblox's defaults
// (measured on a Roblox server, see docs/property-defaults.md) instead of
// "property unavailable" errors.
#[test]
fn instance_new_objects_answer_roblox_defaults() {
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::install_bindings(&lua, &world).unwrap();
    lua.load(r#"
        local label = Instance.new("TextLabel")
        -- Roblox (checked with oc-luau) stores this default as 27, 42, 53 times the
        -- float 1/255, a hair above Color3.fromRGB(27, 42, 53).
        assert(string.format("%.17g", label.TextColor3.R) == "0.10588236153125763", "TextColor3")
        assert(label.TextColor3 ~= Color3.fromRGB(27, 42, 53), "TextColor3 bits")
        assert(label.BackgroundColor3 == Color3.fromRGB(163, 162, 165), "BackgroundColor3")
        assert(label.Font == Enum.Font.Legacy and label.FontSize == Enum.FontSize.Size8, "Font")
        assert(label.TextXAlignment == Enum.TextXAlignment.Center, "TextXAlignment")
        assert(label.TextYAlignment == Enum.TextYAlignment.Center, "TextYAlignment")
        assert(label.TextStrokeColor3 == Color3.new(0, 0, 0), "TextStrokeColor3")
        assert(label.FontFace.Weight == Enum.FontWeight.Regular, "FontFace")

        local emitter = Instance.new("ParticleEmitter")
        assert(emitter.Color.Keypoints[1].Value == Color3.new(1, 1, 1), "ParticleEmitter.Color")
        assert(emitter.Size.Keypoints[1].Value == 1, "ParticleEmitter.Size")
        assert(emitter.Lifetime.Min == 5 and emitter.Lifetime.Max == 10, "ParticleEmitter.Lifetime")
        assert(typeof(emitter.Shape) == "EnumItem", "ParticleEmitter.Shape")

        local highlight = Instance.new("Highlight")
        assert(highlight.FillColor == Color3.new(1, 0, 0), "Highlight.FillColor")
        assert(highlight.OutlineColor == Color3.new(1, 1, 1), "Highlight.OutlineColor")
        assert(highlight.DepthMode == Enum.HighlightDepthMode.AlwaysOnTop, "Highlight.DepthMode")

        assert(Instance.new("UICorner").CornerRadius == UDim.new(0, 8), "UICorner.CornerRadius")
        assert(typeof(Instance.new("Beam").Transparency) == "NumberSequence", "Beam.Transparency")
        assert(typeof(Instance.new("Trail").Color) == "ColorSequence", "Trail.Color")

        -- A value the script sets still wins over the default.
        label.TextColor3 = Color3.new(0, 1, 0)
        assert(label.TextColor3 == Color3.new(0, 1, 0), "set value wins")
    "#).exec().unwrap();
}

// Effect scripts call these constantly; a headless client draws nothing, but
// the calls must succeed (and reject bad arguments as Roblox does).
#[test]
fn effect_methods_exist_and_check_their_arguments() {
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::install_bindings(&lua, &world).unwrap();
    lua.load(r#"
        local emitter = Instance.new("ParticleEmitter", workspace)
        emitter:Emit()
        emitter:Emit(25)
        emitter:FastForward(10)
        emitter:Clear()
        assert(not pcall(function() emitter:Emit("lots") end), "Emit wants a number")
        assert(not pcall(function() emitter:Clear(1) end), "Clear takes no arguments")

        local beam = Instance.new("Beam", workspace)
        beam:SetTextureOffset(0.5)
        beam:SetTextureOffset()
        Instance.new("Trail", workspace):Clear()

        local part = Instance.new("Part")
        assert(part.BrickColor == BrickColor.new("Medium stone grey"), "BrickColor default")
    "#).exec().unwrap();
}

#[test]
fn humanoid_reports_accessories_and_body_parts() {
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::install_bindings(&lua, &world).unwrap();
    lua.load(r#"
        local character = Instance.new("Model", workspace)
        local humanoid = Instance.new("Humanoid", character)
        local head = Instance.new("Part", character); head.Name = "Head"
        local upper = Instance.new("Part", character); upper.Name = "LeftUpperArm"
        local root = Instance.new("Part", character); root.Name = "HumanoidRootPart"
        local stray = Instance.new("Part", workspace); stray.Name = "Head"
        local hat = Instance.new("Accessory", character)
        Instance.new("Folder", character)

        local worn = humanoid:GetAccessories()
        assert(#worn == 1 and worn[1] == hat, "GetAccessories")

        assert(humanoid:GetLimb(head) == Enum.Limb.Head, "GetLimb Head")
        assert(humanoid:GetLimb(upper) == Enum.Limb.LeftArm, "GetLimb R15 arm")
        assert(humanoid:GetLimb(stray) == Enum.Limb.Unknown, "part outside the character")
        assert(humanoid:GetBodyPartR15(upper) == Enum.BodyPartR15.LeftUpperArm, "GetBodyPartR15")
        assert(humanoid:GetBodyPartR15(root) == Enum.BodyPartR15.RootPart, "RootPart")
        assert(not pcall(function() humanoid:GetLimb(nil) end), "argument required")

        humanoid:RemoveAccessories()
        assert(#humanoid:GetAccessories() == 0 and hat.Parent == nil, "RemoveAccessories")
    "#).exec().unwrap();
}

// Every event in Roblox's API can be connected to, and tools raise
// Equipped/Unequipped when they move into or out of a character.
#[test]
fn api_events_connect() {
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::install_bindings(&lua, &world).unwrap();
    lua.load(r#"
        Instance.new("ProximityPrompt").PromptShown:Connect(function() end)
        Instance.new("Frame").MouseWheelForward:Connect(function() end)
        workspace.CurrentCamera.InterpolationFinished:Connect(function() end)
        assert(not pcall(function() return Instance.new("Frame").NotARealEvent:Connect(function() end) end))

    "#).exec().unwrap();
}

// Headless answers for prompts, tools, the camera and input devices: calls
// succeed with what a client with no screen or gamepad would report.
#[test]
fn headless_methods_for_prompts_tools_camera_and_input() {
    let snapshot = json!({"version":1,"sequence":1,"services":{"Players":"players","Workspace":"ws"},
    "nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{}},
        {"id":"players","class_name":"Players","name":"Players","parent":"game","properties":{}},
        {"id":"player","class_name":"Player","name":"Tester","parent":"players",
            "received_creation_complete":true,"properties":{"UserId":77}}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::install_bindings(&lua, &world).unwrap();
    lua.load(r#"
        local mps = game:GetService("MarketplaceService")
        local player = game:GetService("Players"):FindFirstChild("Tester")
        results = {}
        mps.PromptGamePassPurchaseFinished:Connect(function(p, id, bought) results.pass = {p, id, bought} end)
        mps.PromptProductPurchaseFinished:Connect(function(user, id, bought) results.product = {user, id, bought} end)
        mps:PromptGamePassPurchase(player, 123)
        mps:PromptProductPurchase(player, 456)
        mps:PromptPurchase(player, 789)
        assert(not pcall(function() mps:PromptGamePassPurchase(nil, 1) end), "needs a player")

        local tool = Instance.new("Tool")
        activated = 0
        tool.Activated:Connect(function() activated += 1 end)
        tool:Activate()

        local camera = Instance.new("Camera")
        assert(typeof(camera:GetRenderCFrame()) == "CFrame", "GetRenderCFrame")
        assert(camera:GetRoll() == 0)
        camera:SetRoll(0.5)
        assert(camera:GetRoll() == 0.5, "SetRoll")
        assert(#camera:GetPartsObscuringTarget({Vector3.zero}, {}) == 0)

        local uis = game:GetService("UserInputService")
        assert(#uis:GetConnectedGamepads() == 0)
        assert(uis:GetGamepadConnected(Enum.UserInputType.Gamepad1) == false)
        assert(uis:GetStringForKeyCode(Enum.KeyCode.Q) == "Q")
        assert(uis:GetStringForKeyCode(Enum.KeyCode.Seven) == "7")
        assert(uis:GetStringForKeyCode(Enum.KeyCode.LeftShift) == "")
    "#).exec().unwrap();
    super::scheduler::step(&lua, &sched, std::time::Instant::now(), std::time::Duration::from_millis(50));
    lua.load(r#"
        assert(results.pass and results.pass[2] == 123 and results.pass[3] == false, "game pass prompt finished")
        assert(results.product and results.product[1] == 77 and results.product[3] == false, "product prompt finished with UserId")
        assert(activated == 1, "Tool:Activate fires Activated")
    "#).exec().unwrap();
}

// Server-only methods fail on the client with Roblox's own message.
#[test]
fn server_only_methods_fail_with_robloxs_client_message() {
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::install_bindings(&lua, &world).unwrap();
    lua.load(r#"
        local function message(f)
            local ok, err = pcall(f)
            assert(not ok, "expected an error")
            return tostring(err)
        end
        local part = Instance.new("Part", workspace)
        assert(message(function() return part:GetNetworkOwner() end):find("Network Ownership API can only be called from the Server.", 1, true))
        assert(message(function() part:SetNetworkOwner(nil) end):find("Network Ownership API", 1, true))
        local remote = Instance.new("RemoteEvent")
        assert(message(function() remote:FireAllClients() end):find("FireAllClients can only be called from the server", 1, true))
        local http = game:GetService("HttpService")
        assert(message(function() return http:GetAsync("https://example.com") end):find("Http requests can only be executed by game server", 1, true))
        local stores = game:GetService("DataStoreService")
        assert(message(function() return stores:GetDataStore("x") end):find("DataStore can't be accessed from client", 1, true))
        local memory = game:GetService("MemoryStoreService")
        assert(message(function() return memory:GetSortedMap("x") end):find("MemoryStoreService must be called from a Server.", 1, true))
        -- Methods Rove implements are left alone.
        assert(typeof(http:GenerateGUID(false)) == "string")
    "#).exec().unwrap();
}

// Client APIs answered by Roblox's web services. The network is replaced by
// canned replies; scripts wait for the answer the way they do on Roblox.
#[test]
fn web_backed_methods_answer_from_roblox_and_cache() {
    use super::web_lookup::{set_fetch, Fetch, Request};
    use std::sync::{Arc, Mutex};
    struct Canned(Mutex<Vec<String>>);
    impl Fetch for Canned {
        fn fetch(&self, request: &Request) -> Result<serde_json::Value, String> {
            let url = request.url().to_owned();
            self.0.lock().unwrap().push(url.clone());
            Ok(match url.as_str() {
                "https://groups.roblox.com/v2/users/77/groups/roles" => json!({"data": [
                    {"group": {"id": 123, "name": "Builders"}, "role": {"rank": 254, "name": "Admin"}, "isPrimaryGroup": true}
                ]}),
                "https://inventory.roblox.com/v1/users/77/items/GamePass/555" => json!({"data": [{"id": 555}]}),
                "https://inventory.roblox.com/v1/users/77/items/GamePass/556" => json!({"data": []}),
                "https://users.roblox.com/v1/users/1" => json!({"id": 1, "name": "Roblox"}),
                "https://users.roblox.com/v1/users/404" => return Err("HTTP 404 (Not Found)".into()),
                "https://badges.roblox.com/v1/users/77/badges/awarded-dates?badgeIds=42" => json!({"data": [{"badgeId": 42}]}),
                "https://economy.roblox.com/v2/assets/1818/details" => json!({"Name": "Classic Sword", "AssetId": 1818, "PriceInRobux": 0}),
                other => return Err(format!("unexpected request {other}")),
            })
        }
    }
    let snapshot = json!({"version":1,"sequence":1,"services":{"Players":"players"},
    "nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"players","class_name":"Players","name":"Players","parent":"game","properties":{}},
        {"id":"player","class_name":"Player","name":"Tester","parent":"players",
            "received_creation_complete":true,"properties":{"UserId":77}}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua, &sched).unwrap();
    super::install_bindings(&lua, &world).unwrap();
    let canned = Arc::new(Canned(Mutex::new(Vec::new())));
    set_fetch(&lua, canned.clone());
    let script: mlua::Function = lua.load(r#"
        return function()
            local players = game:GetService("Players")
            local p = players:FindFirstChild("Tester")
            results = {}
            results.inGroup = p:IsInGroup(123)
            results.rank = p:GetRankInGroup(123)
            results.role = p:GetRoleInGroup(123)
            results.notIn = p:IsInGroup(999)
            results.name = players:GetNameFromUserIdAsync(1)
            local ok, e = pcall(function() return players:GetNameFromUserIdAsync(404) end)
            results.failed = not ok and tostring(e)
            results.done = true
        end
    "#).eval().unwrap();
    super::scheduler::enqueue(&lua, script, MultiValue::new()).unwrap();
    for _ in 0..400 {
        super::scheduler::step(&lua, &sched, std::time::Instant::now(), std::time::Duration::from_millis(20));
        if lua.load("return results and results.done").eval::<bool>().unwrap_or(false) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    lua.load(r#"
        assert(results.done, "the script finished")
        assert(results.inGroup == true and results.rank == 254 and results.role == "Admin", "group membership")
        assert(results.notIn == false, "not in another group")
        assert(results.name == "Roblox", "GetNameFromUserIdAsync")
        assert(results.failed and results.failed:find("404"), "a missing user fails: " .. tostring(results.failed))
    "#).exec().unwrap();
    let urls = canned.0.lock().unwrap().clone();
    let roles = urls.iter().filter(|u| u.ends_with("/groups/roles")).count();
    assert_eq!(roles, 1, "the user's groups are fetched once and reused: {urls:?}");
}


#[test]
fn lower_case_reads_find_upper_case_members_like_roblox() {
    // Roblox (checked): reads fall back to an upper-case first letter for
    // members, not for writes or children; aliases are distinct functions.
    let snapshot = json!({"version":1,"sequence":0,"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","properties":{}}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    super::world::install(&lua, &world).unwrap();
    lua.load(r#"
        local tb = Instance.new("TextBox")
        tb.Text = "hi"
        assert(tb.text == "hi" and tb.textSize == tb.TextSize)
        assert(not pcall(function() tb.text = "x" end) and tb.Text == "hi")
        assert(not pcall(function() return tb.tEXT end))
        local f = Instance.new("Folder") f.Name = "Thing" f.Parent = tb
        assert(not pcall(function() return tb.thing end))
        local g = Instance.new("Folder") g.Name = "text" g.Parent = tb
        assert(tb.text == g)
        assert(tb.clone ~= tb.Clone and tb.clone == tb.clone)
    "#).exec().unwrap();
}

#[test]
fn script_member_errors_match_roblox() {
    // Roblox (all checked on a server): namecall finds methods only, methods
    // and events cannot be assigned, read-only properties name themselves,
    // services keep their Parent and long names are cut.
    let lua = Lua::new();
    let ctx = fixture();
    super::world::install(&lua, &ctx).unwrap();
    lua.load(r#"
        local function err(f) local ok, e = pcall(f) assert(not ok) return e end
        local part = workspace.Part
        assert(err(function() return part:Name() end) == 'Name is not a valid member of Part "Workspace.Part"')
        assert(err(function() return workspace:Part() end) == 'Part is not a valid member of Workspace "Workspace"')
        assert(err(function() part.Destroy = 1 end) == 'Destroy is not a valid member of Part "Workspace.Part"')
        assert(err(function() part.Mass = 1 end) == 'Unable to assign property Mass. Property is read only')
        assert(err(function() part.ClassName = 'x' end) == 'Unable to assign property ClassName. Property is read only')
        assert(err(function() part.Parent = part end) == 'Attempt to set Workspace.Part as its own parent')
        assert(err(function() workspace:Destroy() end) == 'The Parent property of Workspace is locked')
        assert(err(function() workspace:Clone() end) == 'Workspace cannot be cloned')
        assert(string.find(err(function() return game[nil] end), 'invalid argument #2 (string expected, got nil)', 1, true))
        part.Name = string.rep('x', 150)
        assert(#part.Name == 100)
        assert(err(function() part.Name = string.rep('x', 200000) end)
            == 'Unable to assign property Name. Provided string length (200000) is greater than or equal to max length (200000)')
    "#).exec().unwrap();
}

#[test]
fn service_provider_members_exist_only_on_the_data_model() {
    // Roblox (checked): workspace.GetService is "GetService is not a valid
    // member of Workspace "Workspace"" (also FindService and service, and
    // through namecall); the DataModel keeps them.
    let lua = Lua::new();
    let ctx = fixture();
    super::world::install(&lua, &ctx).unwrap();
    lua.load(r#"
        local function err(f) local ok, e = pcall(f) assert(not ok) return e end
        assert(err(function() return workspace.GetService end) == 'GetService is not a valid member of Workspace "Workspace"')
        assert(err(function() return workspace:GetService("Workspace") end) == 'GetService is not a valid member of Workspace "Workspace"')
        assert(err(function() return workspace.FindService end) == 'FindService is not a valid member of Workspace "Workspace"')
        assert(err(function() return workspace.service end) == 'service is not a valid member of Workspace "Workspace"')
        assert(err(function() return workspace.Part.GetService end) == 'GetService is not a valid member of Part "Workspace.Part"')
        assert(type(game.GetService) == "function" and type(game.FindService) == "function")
        assert(type(workspace.FindFirstChild) == "function")
    "#).exec().unwrap();
}

#[test]
fn service_names_are_read_as_reflection_strings() {
    // Roblox (checked on a server): GetService/FindService/service read the
    // name as a reflection string. Any table is "{}", numbers are "%.20g"
    // text, a known reflection name that is no service gives nil, an
    // unknown one fails; Instances and functions read as known names
    // ("Instance", "function") and give nil.
    let lua = Lua::new();
    let ctx = fixture();
    super::world::install(&lua, &ctx).unwrap();
    lua.load(r#"
        local function err(f) local ok, e = pcall(f) assert(not ok, "expected an error") return e end
        for _, m in {"GetService", "FindService", "service"} do
            assert(err(function() return game[m](game, {}) end) == "'{}' is not a valid Service name")
            assert(err(function() return game[m](game, {a = 1}) end) == "'{}' is not a valid Service name")
            assert(err(function() return game[m](game, true) end) == "'true' is not a valid Service name")
            assert(err(function() return game[m](game, 0.1) end) == "'0.10000000000000000555' is not a valid Service name")
            assert(err(function() return game[m](game, 0/0) end) == "'NAN' is not a valid Service name")
            assert(err(function() return game[m](game, "a\0b") end) == "'a' is not a valid Service name")
            assert(err(function() return game[m](game, "PLAYERS") end) == "'PLAYERS' is not a valid Service name")
            assert(err(function() return game[m](game) end) == "Argument 1 missing or nil")
            assert(game[m](game, "Part") == nil and game[m](game, "Position") == nil)
            assert(game[m](game, "Plastic") == nil and game[m](game, "int") == nil)
            assert(game[m](game, workspace) == nil and game[m](game, print) == nil)
        end
        -- Roblox (checked on a server): services a game does not hold give nil
        -- (LoginService, read by Pet Simulator 99) or are refused by name.
        assert(game:GetService("LoginService") == nil)
        assert(err(function() return game:GetService("AccountService") end) == "'AccountService' is not a valid Service name")
        assert(err(function() return game:GetService("TaskScheduler") end) == "Invalid parent for Service. TaskScheduler cannot be parented to Game .")
    "#).exec().unwrap();
}

/// Clones of one source share the values they got from it; every clone still
/// reads, writes and remaps references exactly as an independent copy.
#[test]
fn clones_share_source_values_and_stay_independent() {
    let snapshot = json!({"version":1,"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{}},
        {"id":"m","class_name":"Model","name":"Template","parent":"ws","properties":{}},
        {"id":"p","class_name":"Part","name":"Body","parent":"m","properties":{
            "Transparency":0.25,"Reflectance":0.5,"Anchored":true,"Size":{"$vector3":[3,4,5]}}},
        {"id":"v","class_name":"ObjectValue","name":"Link","parent":"m","properties":{"Value":{"$ref":"p"}}}
    ],"services":{"Workspace":"ws"}});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    super::world::install(&lua, &world).unwrap();
    super::services::install(&lua, &world).unwrap();
    lua.load(
        r#"
        local template = workspace.Template
        local a, b, c = template:Clone(), template:Clone(), template:Clone()
        for _, m in {a, b, c} do
            m.Parent = workspace
            assert(m.Body.Transparency == 0.25 and m.Body.Reflectance == 0.5 and m.Body.Anchored == true)
            assert(m.Body.Size.X == 3 and m.Body.Size.Y == 4 and m.Body.Size.Z == 5)
            assert(m.Link.Value == m.Body, "reference remapped to the clone's own part")
        end
        a.Body.Transparency = 0.75
        template.Body.Reflectance = 0
        assert(a.Body.Transparency == 0.75 and b.Body.Transparency == 0.25 and c.Body.Transparency == 0.25)
        assert(template.Body.Reflectance == 0 and a.Body.Reflectance == 0.5 and b.Body.Reflectance == 0.5)
        local d = template:Clone()
        assert(d.Body.Reflectance == 0 and d.Body.Transparency == 0.25)
    "#,
    )
    .exec()
    .unwrap();
    let w = world.borrow();
    let parts: Vec<_> = w
        .nodes
        .iter()
        .filter(|(id, n)| n.name == "Body" && id.as_str() != "p")
        .map(|(_, n)| n.data.as_ref().unwrap().properties.clone())
        .collect();
    assert_eq!(parts.len(), 4);
    // The three clones made before the template changed share one map; the
    // one made after holds the template's new values.
    let sharing = parts.iter().filter(|p| parts.iter().filter(|q| p.shares_with(q)).count() >= 3).count();
    assert_eq!(sharing, 3);
}

#[test]
fn attribute_holders_only_materialize_number_and_vector3_and_drop_stale_holders_on_retype() {
    let snapshot = json!({"version":1,"sequence":1,"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{}},
        {"id":"part","class_name":"Part","name":"Target","parent":"ws","properties":{},
            "attributes_known":true,
            "attributes":{
                "Title":"Crossroads",
                "Enabled":true,
                "Score":9,
                "GridPos":{"$vector3":[1,2,3]},
                "Grid2D":{"$vector2":[4,5]}
            }},
        {"id":"real_attr","class_name":"StringValue","name":"$AttributeRealString","parent":"part","properties":{"Value":"replicated"}}
    ],"services":{"Workspace":"ws"}});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    super::numeric::install(&lua).unwrap();
    super::signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();
    super::services::install(&lua, &world).unwrap();

    lua.load(
        r#"
        local p = workspace.Target
        assert(p:GetAttribute("Title") == "Crossroads")
        assert(p:GetAttribute("Enabled") == true)
        assert(p:FindFirstChild("$AttributeTitle") == nil)
        assert(p:FindFirstChild("$AttributeEnabled") == nil)
        assert(workspace:FindFirstChild("$AttributeTitle", true) == nil)
        assert(workspace:FindFirstChild("$AttributeEnabled", true) == nil)

        local score = p:FindFirstChild("$AttributeScore")
        assert(score ~= nil and score.ClassName == "NumberValue" and score.Value == 9)
        local grid = p:FindFirstChild("$AttributeGridPos")
        assert(grid ~= nil and grid.ClassName == "Vector3Value" and grid.Value == Vector3.new(1, 2, 3))
        local grid2d = p:FindFirstChild("$AttributeGrid2D")
        assert(grid2d ~= nil and grid2d.ClassName == "Vector3Value" and grid2d.Value == Vector3.new(4, 5, 0))
        local real = p:FindFirstChild("$AttributeRealString")
        assert(real ~= nil and real.ClassName == "StringValue" and real.Value == "replicated")

        p:SetAttribute("Score", "nine")
        assert(p:GetAttribute("Score") == "nine")
        assert(p:FindFirstChild("$AttributeScore") == nil)

        p:SetAttribute("GridPos", false)
        assert(p:GetAttribute("GridPos") == false)
        assert(p:FindFirstChild("$AttributeGridPos") == nil)

        p:SetAttribute("Team", "Red")
        assert(p:GetAttribute("Team") == "Red")
        assert(p:FindFirstChild("$AttributeTeam") == nil)

        p:SetAttribute("Score", 42)
        local score2 = p:FindFirstChild("$AttributeScore")
        assert(score2 ~= nil and score2.ClassName == "NumberValue" and score2.Value == 42)
    "#,
    )
    .exec()
    .unwrap();

    let delta = json!({
        "version": 1,
        "delta": true,
        "sequence": 2,
        "actions": [{
            "sequence": 2,
            "kind": "attribute",
            "id": "part",
            "attribute_update": {"name": "Score", "known": true, "value": "reset"}
        }]
    });
    super::world::apply_delta_with_lua(&lua, &world, &delta, None).unwrap();
    lua.load(
        r#"
        local p = workspace.Target
        assert(p:GetAttribute("Score") == "reset")
        assert(p:FindFirstChild("$AttributeScore") == nil)
    "#,
    )
    .exec()
    .unwrap();
}
