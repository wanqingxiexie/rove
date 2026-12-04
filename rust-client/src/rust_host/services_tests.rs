use super::{
    services, signals,
    world::{self, World, WorldRef},
};
use mlua::{Lua, Value};
use serde_json::json;
use std::{cell::RefCell, rc::Rc};

fn fixture() -> WorldRef {
    let snapshot = json!({"version":1,"sequence":1,"services":{
        "Players":"players","HttpService":"http","CollectionService":"collection",
        "RunService":"run","TestService":"test","Debris":"debris","Stats":"stats",
        "StarterGui":"starter_gui"
    },"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{},"server_owned":true},
        {"id":"players","class_name":"Players","name":"Players","parent":"game","properties":{},"server_owned":true},
        {"id":"http","class_name":"HttpService","name":"HttpService","parent":"game","properties":{},"server_owned":true},
        {"id":"collection","class_name":"CollectionService","name":"CollectionService","parent":"game","properties":{},"server_owned":true},
        {"id":"run","class_name":"RunService","name":"RunService","parent":"game","properties":{},"server_owned":true},
        {"id":"test","class_name":"TestService","name":"TestService","parent":"game","properties":{},"server_owned":true},
        {"id":"debris","class_name":"Debris","name":"Debris","parent":"game","properties":{},"server_owned":true},
        {"id":"stats","class_name":"Stats","name":"Stats","parent":"game","properties":{},"server_owned":true},
        {"id":"starter_gui","class_name":"StarterGui","name":"StarterGui","parent":"game","properties":{},"server_owned":true},
        {"id":"network","class_name":"Folder","name":"Network","parent":"stats","properties":{},"server_owned":true},
        {"id":"server_stats","class_name":"Folder","name":"ServerStatsItem","parent":"network","properties":{},"server_owned":true},
        {"id":"ping","class_name":"StatsItem","name":"Data Ping","parent":"server_stats","properties":{},"server_owned":true},
        {"id":"player","class_name":"Player","name":"Tester","parent":"players","properties":{"UserId":42},"server_owned":true},
        {"id":"part","class_name":"Part","name":"TaggedPart","parent":"game","properties":{},"server_owned":true,"collection_tags_known":true,"collection_tags":[]}
    ]});
    Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()))
}

fn setup() -> (Lua, WorldRef) {
    let lua = Lua::new();
    let world = fixture();
    world::install(&lua, &world).unwrap();
    signals::install(&lua, &world).unwrap();
    services::install(&lua, &world).unwrap();
    (lua, world)
}

#[test]
fn http_service_json_and_url_methods_use_bounded_codec() {
    let (lua, _world) = setup();
    let encoded: String = lua
        .load(
            r#"
        local http = game:GetService("HttpService")
        return http:JSONEncode({ok=true, values={1, 2}})
    "#,
        )
        .eval()
        .unwrap();
    assert_eq!(encoded, r#"{"ok":true,"values":[1,2]}"#);
    let url: String = lua
        .load(r#"return game:GetService("HttpService"):UrlEncode("hi there!")"#)
        .eval()
        .unwrap();
    assert_eq!(url, "hi%20there%21");
    let decoded: Value = lua
        .load(r#"return game:GetService("HttpService"):JSONDecode("[1,2]")"#)
        .eval()
        .unwrap();
    assert!(matches!(decoded, Value::Table(_)));
}

#[test]
fn collection_service_preserves_unknown_tag_state_and_records_local_changes() {
    let (lua, world) = setup();
    let bootstrap_mutations = world.borrow().effects["mutations"]
        .as_array()
        .unwrap()
        .len();
    // Unreceived tag state reads as no tags (Roblox scripts never see an error).
    let unknown: mlua::Table = lua.load(r#"return game:GetService("CollectionService"):GetTags(game:GetService("Players"):GetPlayers()[1])"#).eval().unwrap();
    assert_eq!(unknown.raw_len(), 0);
    lua.load(r#"game:GetService("CollectionService"):AddTag(game:FindFirstChild("TaggedPart"), "test-tag")"#).exec().unwrap();
    let tagged: bool = lua.load(r#"return game:GetService("CollectionService"):HasTag(game:FindFirstChild("TaggedPart"), "test-tag")"#).eval().unwrap();
    assert!(tagged);
    assert_eq!(
        world.borrow().effects["mutations"][bootstrap_mutations],
        json!({"kind":"set_tags","id":"part","tags":["test-tag"]})
    );
}

#[test]
fn players_and_runservice_reflect_fixture_and_local_client_mode() {
    let (lua, _world) = setup();
    let count: i64 = lua
        .load(r#"return #game:GetService("Players"):GetPlayers()"#)
        .eval()
        .unwrap();
    assert_eq!(count, 1);
    let user_id: i64 = lua
        .load(r#"return game:GetService("Players"):GetPlayerByUserId(42).UserId"#)
        .eval()
        .unwrap();
    assert_eq!(user_id, 42);
    let is_client: bool = lua
        .load(r#"return game:GetService("RunService"):IsClient()"#)
        .eval()
        .unwrap();
    let is_server: bool = lua
        .load(r#"return game:GetService("RunService"):IsServer()"#)
        .eval()
        .unwrap();
    assert!(is_client);
    assert!(!is_server);
}

#[test]
fn user_settings_creates_only_local_defaults() {
    let (lua, world) = setup();
    let sensitivity: f64 = lua
        .load(r#"return UserSettings():GetService("UserGameSettings").MouseSensitivity"#)
        .eval()
        .unwrap();
    assert_eq!(sensitivity, 1.0);
    let settings_id = world.borrow().services["UserSettings"].clone();
    assert!(!world.borrow().nodes[&settings_id].server_owned);
    let writable: bool = lua
        .load(
            r#"
            local settings = UserSettings():GetService("UserGameSettings")
            settings.MouseSensitivity = 1.5
            return settings.MouseSensitivity == 1.5
        "#,
        )
        .eval()
        .unwrap();
    assert!(writable);
    let readonly = lua
        .load(
            r#"
            local settings = UserSettings():GetService("UserGameSettings")
            settings.IsUsingCameraYInverted = true
        "#,
        )
        .exec();
    assert!(readonly.is_err());
}

#[test]
fn stats_reads_only_fixture_measured_rtt() {
    let (lua, world) = setup();
    world.borrow_mut().snapshot["session_stats"] = json!({"network_rtt_ms":28.375});
    let value: f64 = lua.load(r#"return game:GetService("Stats").Network:FindFirstChild("ServerStatsItem"):FindFirstChild("Data Ping"):GetValue()"#).eval().unwrap();
    assert_eq!(value, 28.375);
}

#[test]
fn stats_data_rates_come_from_the_session() {
    let (lua, world) = setup();
    let read = "local s = game:GetService('Stats') return s.DataReceiveKbps, s.DataSendKbps";
    // No measurement yet: 0, as before the first second of a Roblox session.
    assert_eq!(lua.load(read).eval::<(f64, f64)>().unwrap(), (0.0, 0.0));
    world.borrow_mut().snapshot["session_stats"] =
        json!({"network_rtt_ms":30.0,"data_receive_kbps":42.5,"data_send_kbps":3.25});
    assert_eq!(lua.load(read).eval::<(f64, f64)>().unwrap(), (42.5, 3.25));
}

#[test]
fn private_server_id_and_owner_come_from_the_join() {
    let (lua, world) = setup();
    let read = "return game.PrivateServerId, game.PrivateServerOwnerId, game.VIPServerId, game.VIPServerOwnerId";
    // A public server: Roblox's "" and 0.
    assert_eq!(
        lua.load(read).eval::<(String, i64, String, i64)>().unwrap(),
        (String::new(), 0, String::new(), 0)
    );
    world.borrow_mut().snapshot["private_server"] =
        json!({"id":"5f0b7f0e-2c1a-4d7e-9a43-0c2f9d1e8b77","owner_id":11223344});
    let id = "5f0b7f0e-2c1a-4d7e-9a43-0c2f9d1e8b77".to_owned();
    assert_eq!(
        lua.load(read).eval::<(String, i64, String, i64)>().unwrap(),
        (id.clone(), 11223344, id, 11223344)
    );
}

#[test]
fn stats_globals_use_the_same_service_and_only_actual_session_values() {
    let (lua, world) = setup();
    lua.load(
        r#"
        assert(Stats == stats and Stats() == game:GetService('Stats'))
        local ping = stats().Network.ServerStatsItem['Data Ping']
        assert(not pcall(function() return ping:GetValue() end))
    "#,
    )
    .exec()
    .unwrap();
    world.borrow_mut().snapshot["session_stats"] = json!({"network_rtt_ms":31.25});
    assert_eq!(
        lua.load("return Stats().Network.ServerStatsItem['Data Ping']:GetValue()")
            .eval::<f64>()
            .unwrap(),
        31.25
    );
}

#[test]
fn stats_globals_create_one_local_service_when_snapshot_has_none() {
    let world = Rc::new(RefCell::new(
        World::from_snapshot(&json!({"version":1,"nodes":[],"services":{}}), None).unwrap(),
    ));
    let lua = Lua::new();
    signals::install(&lua, &world).unwrap();
    world::install(&lua, &world).unwrap();
    services::install(&lua, &world).unwrap();
    lua.load(
        r#"
        assert(game:FindService('Stats') == nil)
        local service = stats()
        assert(service == Stats() and service == game:GetService('Stats'))
        assert(service:IsA('Stats') and service.Parent == game)
    "#,
    )
    .exec()
    .unwrap();
    let state = world.borrow();
    let nodes: Vec<_> = state
        .nodes
        .values()
        .filter(|node| node.class_name == "Stats")
        .collect();
    assert_eq!(nodes.len(), 1);
    assert!(!nodes[0].server_owned);
    assert!(state.snapshot.get("session_stats").is_none());
}

#[test]
fn debris_runs_subtree_events_and_releases_pending_scripts() {
    use super::{bindables, scheduler};
    use std::time::{Duration, Instant};
    let (lua, world) = setup();
    let sched=Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua,&sched).unwrap();
    bindables::install(&lua,&world).unwrap();
    lua.load(r#"
        root=Instance.new('Folder',game); root.Name='temporary'
        child=Instance.new('BindableFunction',root); child.Name='callback'
        leaf=Instance.new('Part',child); leaf.Name='leaf'
        destroying=0; removed={}; invoke_done=false; child_done=false
        for _,item in ipairs({root,child,leaf}) do item.Destroying:Connect(function() destroying+=1 end) end
        connection=leaf.Changed:Connect(function() end)
        game.DescendantRemoving:Connect(function(item) table.insert(removed,item.Name) end)
        task.spawn(function() local ok,err=pcall(function() child:Invoke() end); invoke_done=not ok and string.find(err,'destroyed')~=nil end)
        task.spawn(function() child_done=root:WaitForChild('never')==nil end)
        game:GetService('Debris'):AddItem(root,0)
    "#).exec().unwrap();
    assert!(scheduler::step(&lua,&sched,Instant::now(),Duration::from_millis(100)).errors.is_empty());
    services::tick(&lua,&world).unwrap();
    let report=scheduler::step(&lua,&sched,Instant::now(),Duration::from_millis(100));
    assert!(report.errors.is_empty(),"{:?}",report.errors);
    lua.load("assert(destroying==3 and table.concat(removed,',')=='temporary,callback,leaf'); assert(invoke_done and child_done and not connection.Connected); assert(root.Parent==nil and child.Parent==nil and leaf.Parent==nil); root:Destroy()")
        .exec().unwrap();
    let world=world.borrow();
    let destroys=world.effects["mutations"].as_array().unwrap().iter().filter(|row|row["kind"]=="destroy").collect::<Vec<_>>();
    assert_eq!(destroys.len(),1);
    assert_eq!(destroys[0]["ids"].as_array().unwrap().len(),3);
}

#[test]
fn debris_overflow_uses_full_destruction_and_keeps_new_items_queued() {
    use super::scheduler;
    use std::time::{Duration,Instant};
    let (lua,world)=setup();
    let sched=Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua,&sched).unwrap();
    lua.load(r#"
        debris=game:GetService('Debris'); oldest=Instance.new('Folder',game)
        child=Instance.new('Part',oldest); destroyed=0
        child.Destroying:Connect(function() destroyed+=1 end)
        connection=child.Changed:Connect(function() end)
        debris:AddItem(oldest,60)
        for i=1,1000 do newest=Instance.new('Part',game); debris:AddItem(newest,60) end
    "#).exec().unwrap();
    let report=scheduler::step(&lua,&sched,Instant::now(),Duration::from_millis(100));
    assert!(report.errors.is_empty(),"{:?}",report.errors);
    lua.load("assert(destroyed==1 and not connection.Connected and oldest.Parent==nil and child.Parent==nil and newest.Parent==game)").exec().unwrap();
    let world=world.borrow();
    assert_eq!(world.effects["mutations"].as_array().unwrap().iter().filter(|row|row["kind"]=="destroy").count(),1);
}

#[test]
fn debris_zero_lifetime_destroys_the_local_item_on_tick() {
    let (lua, world) = setup();
    lua.load(
        r#"
        local item = Instance.new("Part")
        game:GetService("Debris"):AddItem(item, 0)
    "#,
    )
    .exec()
    .unwrap();
    services::tick(&lua, &world).unwrap();
    assert!(world
        .borrow()
        .nodes
        .values()
        .any(|node| node.class_name == "Part" && node.destroyed));
}

#[test]
fn local_player_unknown_is_nil_and_user_settings_use_internal_local_nodes() {
    let (lua, world) = setup();
    let unknown: Value = lua
        .load("return game:GetService('Players').LocalPlayer")
        .eval()
        .unwrap();
    assert!(matches!(unknown, Value::Nil));
    let (settings_name, game_name, sensitivity): (String, String, f64) = lua
        .load(
            r#"
        local settings=UserSettings()
        local gameSettings=settings:FindFirstChild('GameSettings')
        return settings.Name, gameSettings.Name, gameSettings.MouseSensitivity
    "#,
        )
        .eval()
        .unwrap();
    assert_eq!(settings_name, "GlobalBasicSettings");
    assert_eq!(game_name, "GameSettings");
    assert_eq!(sensitivity, 1.0);
    assert!(world
        .borrow()
        .nodes
        .values()
        .any(|n| n.class_name == "UserSettings"));
    assert!(world
        .borrow()
        .nodes
        .values()
        .any(|n| n.class_name == "UserGameSettings"));
}

#[test]
fn get_mouse_uses_valid_local_player_metadata_not_a_property_copy() {
    let snapshot = json!({
        "version":1,"sequence":0,"local_player":"local-player",
        "services":{"Players":"players"},
        "nodes":[
            {"id":"game","class_name":"DataModel","name":"game","server_owned":true},
            {"id":"players","class_name":"Players","name":"Players","parent":"game","server_owned":true,"properties":{}},
            {"id":"local-player","class_name":"Player","name":"Local","parent":"players","server_owned":true,"properties":{"UserId":42}},
            {"id":"other-player","class_name":"Player","name":"Other","parent":"players","server_owned":true,"properties":{"UserId":99}}
        ]
    });
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    world::install(&lua, &world).unwrap();
    signals::install(&lua, &world).unwrap();
    services::install(&lua, &world).unwrap();

    // The Players node deliberately has no LocalPlayer property. Identity is
    // session metadata, while the Player's own received UserId stays intact.
    let (user_id, mouse_name, mouse_class, icon_empty, filter_nil, same_mouse,
        has_button_signal, public_create_denied): (u64, String, String, bool, bool, bool, bool, bool) = lua
        .load(r#"
            local player = game:GetService('Players').LocalPlayer
            local mouse = player:GetMouse()
            return player.UserId, mouse.Name, mouse.ClassName,
                mouse.Icon == '', mouse.TargetFilter == nil,
                player:GetMouse() == mouse, mouse.Button1Down ~= nil,
                not pcall(function() Instance.new('PlayerMouse') end)
        "#)
        .eval()
        .unwrap();
    assert_eq!(user_id, 42);
    assert_eq!(mouse_name, "Mouse");
    assert_eq!(mouse_class, "PlayerMouse");
    assert!(icon_empty && filter_nil && same_mouse && has_button_signal);
    assert!(public_create_denied, "PlayerMouse must stay non-creatable in Instance.new");

    let other = world::instance(&lua, &world, "other-player").unwrap();
    lua.globals().set("other_player", other).unwrap();
    let error = lua
        .load("return other_player:GetMouse()")
        .eval::<Value>()
        .unwrap_err()
        .to_string();
    assert!(error.contains("GetMouse requires LocalPlayer"), "{error}");
}

#[test]
fn datamodel_is_loaded_reflects_only_received_replication_state() {
    let (lua, world) = setup();
    let before: bool = lua.load("return game:IsLoaded()").eval().unwrap();
    assert!(!before);
    world.borrow_mut().snapshot["initial_replication_complete"] = json!(true);
    let after: bool = lua.load("return game:IsLoaded()").eval().unwrap();
    assert!(after);
}

#[test]
fn engine_globals_are_local_singletons_with_explicit_unavailable_operations() {
    let (lua, world) = setup();
    let bootstrap_mutations = world.borrow().effects.get("mutations").cloned();
    lua.load(r#"
        local global, plugins = settings(), PluginManager()
        assert(global == settings() and plugins == PluginManager())
        assert(global.Name == 'GlobalSettings' and global.ClassName == 'GlobalSettings')
        assert(global:IsA('GenericSettings') and global:IsA('ServiceProvider'))
        assert(plugins.Name == 'PluginManager' and plugins:IsA('Instance'))
        assert(global.Parent == nil and plugins.Parent == nil)
        assert(game:FindService('PluginManager') == nil)
        local ok, message = pcall(function() global:GetFFlag('missing') end)
        assert(not ok and string.find(tostring(message), 'engine flag values are unavailable', 1, true))
        ok, message = pcall(function() plugins:CreatePlugin() end)
        assert(not ok and string.find(tostring(message), 'PluginSecurity is unavailable', 1, true))
        assert(not pcall(settings, true) and not pcall(PluginManager, 'x'))
    "#).exec().unwrap();
    assert_eq!(
        world.borrow().effects.get("mutations"),
        bootstrap_mutations.as_ref()
    );
}

fn collection_runtime() -> (Lua, WorldRef, super::scheduler::SchedulerRef) {
    let (lua, ctx) = setup();
    let sched=Rc::new(RefCell::new(super::scheduler::Scheduler::new()));
    super::scheduler::install(&lua,&sched).unwrap();
    lua.load(r#"
        collection=game:GetService('CollectionService'); events={}
        collection:GetInstanceAddedSignal('watch'):Connect(function(item) table.insert(events,'+'..item.Name) end)
        collection:GetInstanceRemovedSignal('watch'):Connect(function(item) table.insert(events,'-'..item.Name) end)
    "#).exec().unwrap();
    (lua,ctx,sched)
}
fn collection_pump(lua: &Lua, sched: &super::scheduler::SchedulerRef) {
    let report=super::scheduler::step(lua,sched,std::time::Instant::now(),std::time::Duration::from_millis(100));
    assert!(report.errors.is_empty(),"{:?}",report.errors);
}

#[test]
fn collection_membership_follows_local_subtrees_and_destruction() {
    let (lua,ctx,sched)=collection_runtime();
    lua.load(r#"
        folder=Instance.new('Folder'); part=Instance.new('Part',folder); part.Name='child'; part:AddTag('watch')
        assert(#collection:GetTagged('watch')==0)
        folder.Parent=game
        assert(#collection:GetTagged('watch')==1)
        local second=Instance.new('Folder',game)
        folder.Parent=second
        folder.Parent=nil
        folder.Parent=game
        game:GetService('Debris'):AddItem(folder,0)
    "#).exec().unwrap();
    services::tick(&lua,&ctx).unwrap();
    collection_pump(&lua,&sched);
    assert_eq!(lua.load("return table.concat(events,',')").eval::<String>().unwrap(),"+child,-child,+child,-child");
    lua.load("assert(#collection:GetTagged('watch')==0); folder:Destroy()").exec().unwrap();
    collection_pump(&lua,&sched);
    assert_eq!(lua.load("return #events").eval::<usize>().unwrap(),4);
}

#[test]
fn collection_membership_replays_ordered_received_changes_and_ignores_duplicates() {
    let (lua,ctx,sched)=collection_runtime();
    let delta=json!({"version":1,"delta":true,"sequence":8,"actions":[
        {"kind":"create","sequence":2,"node":{"id":"folder","class_name":"Folder","name":"folder","parent":null}},
        {"kind":"create","sequence":3,"node":{"id":"tagged","class_name":"Part","name":"received","parent":"folder","collection_tags_known":true,"collection_tags":["watch"]}},
        {"kind":"set","sequence":4,"id":"folder","fields":{"Parent":{"$ref":"game"}}},
        {"kind":"set_tags","sequence":5,"id":"tagged","tags":[]},
        {"kind":"set","sequence":6,"id":"tagged","fields":{},"tag_snapshot":{"collection_tags_known":true,"collection_tags":["watch"]}},
        {"kind":"set_property","sequence":7,"id":"folder","key":"Parent","value":null},
        {"kind":"destroy","sequence":8,"id":"folder"}
    ]});
    world::apply_delta_with_lua(&lua,&ctx,&delta,None).unwrap();
    collection_pump(&lua,&sched);
    assert_eq!(lua.load("return table.concat(events,',')").eval::<String>().unwrap(),"+received,-received,+received,-received");
    world::apply_delta_with_lua(&lua,&ctx,&delta,None).unwrap();
    collection_pump(&lua,&sched);
    assert_eq!(lua.load("return #events").eval::<usize>().unwrap(),4);
}

#[test]
fn collection_membership_is_silent_for_detached_tags_and_rejected_transactions() {
    let (lua,ctx,sched)=collection_runtime();
    world::apply_delta_with_lua(&lua,&ctx,&json!({"version":1,"delta":true,"sequence":3,"actions":[
        {"kind":"create","sequence":2,"node":{"id":"detached","class_name":"Part","name":"detached","parent":null,"collection_tags_known":true,"collection_tags":[]}},
        {"kind":"set","sequence":3,"id":"detached","fields":{},"tag_snapshot":{"collection_tags":["watch"]}}
    ]}),None).unwrap();
    let rejected=world::apply_delta_with_lua(&lua,&ctx,&json!({"version":1,"delta":true,"sequence":5,"actions":[
        {"kind":"set","sequence":4,"id":"detached","property":"Parent","value":{"$ref":"game"}},
        {"kind":"invalid","sequence":5}
    ]}),None);
    assert!(rejected.is_err());
    collection_pump(&lua,&sched);
    assert_eq!(lua.load("return #events").eval::<usize>().unwrap(),0);
    assert_eq!(ctx.borrow().sequence,3);
    world::apply_delta_with_lua(&lua,&ctx,&json!({"version":1,"delta":true,"sequence":4,"actions":[
        {"kind":"set","sequence":4,"id":"detached","property":"Parent","value":{"$ref":"game"}}
    ]}),None).unwrap();
    collection_pump(&lua,&sched);
    assert_eq!(lua.load("return table.concat(events,',')").eval::<String>().unwrap(),"+detached");
}

#[test]
fn localization_service_returns_a_translator_and_passes_text_through() {
    let snapshot = json!({"version":1,"sequence":0,"services":{"LocalizationService":"loc"},"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{},"server_owned":true},
        {"id":"loc","class_name":"LocalizationService","name":"LocalizationService","parent":"game","properties":{},"server_owned":true}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    crate::rust_host::install_bindings(&lua, &world).unwrap();
    let out: (String, String) = lua
        .load(r#"
            local ls = game:GetService('LocalizationService')
            local t = ls:GetTranslatorForPlayer(nil)
            return t.ClassName, t:Translate(game, 'hello')
        "#)
        .eval()
        .unwrap();
    assert_eq!(out.0, "Translator");
    assert_eq!(out.1, "hello");
}

fn is_valid_uppercase_uuid_v4(uuid: &str, wrapped: bool) -> bool {
    let bare = if wrapped {
        if uuid.len() != 38 || !uuid.starts_with('{') || !uuid.ends_with('}') {
            return false;
        }
        &uuid[1..37]
    } else {
        if uuid.len() != 36 {
            return false;
        }
        uuid
    };
    let bytes = bare.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        if matches!(index, 8 | 13 | 18 | 23) {
            if byte != b'-' {
                return false;
            }
        } else if !matches!(byte, b'0'..=b'9' | b'A'..=b'F') {
            return false;
        }
    }
    bytes[14] == b'4' && matches!(bytes[19], b'8' | b'9' | b'A' | b'B')
}

#[test]
fn http_service_generate_guid_formats_rfc4122_v4_entropy_and_rejects_bad_args() {
    let (lua, _world) = setup();
    let (default_guid, nil_guid, true_guid, bare_guid, second_bare): (
        String,
        String,
        String,
        String,
        String,
    ) = lua
        .load(
            r#"
            local http = game:GetService("HttpService")
            return http:GenerateGUID(),
                http:GenerateGUID(nil),
                http:GenerateGUID(true),
                http:GenerateGUID(false),
                http:GenerateGUID(false)
        "#,
        )
        .eval()
        .unwrap();

    assert!(is_valid_uppercase_uuid_v4(&default_guid, true), "{default_guid}");
    assert!(is_valid_uppercase_uuid_v4(&nil_guid, true), "{nil_guid}");
    assert!(is_valid_uppercase_uuid_v4(&true_guid, true), "{true_guid}");
    assert!(is_valid_uppercase_uuid_v4(&bare_guid, false), "{bare_guid}");
    assert!(is_valid_uppercase_uuid_v4(&second_bare, false), "{second_bare}");
    assert_ne!(default_guid, nil_guid);
    assert_ne!(bare_guid, second_bare);

    lua.load(
        r#"
        local http = game:GetService("HttpService")
        assert(not pcall(function() http:GenerateGUID(0) end))
        assert(not pcall(function() http:GenerateGUID(1) end))
        assert(not pcall(function() http:GenerateGUID("false") end))
        assert(not pcall(function() http:GenerateGUID("true") end))
        assert(not pcall(function() http:GenerateGUID({}) end))
        assert(not pcall(function() http:GenerateGUID(game) end))
        assert(not pcall(function() http:GenerateGUID(true, false) end))
        assert(not pcall(function() http.GenerateGUID(game, false) end))
    "#,
    )
    .exec()
    .unwrap();
}

#[test]
fn http_service_url_encode_follows_rfc3986_and_enforces_1mib_bound() {
    let (lua, _world) = setup();
    let (unreserved, reserved, utf8_and_nul, exact_mib_len): (String, String, String, usize) = lua
        .load(
            r#"
            local http = game:GetService("HttpService")
            local unreserved = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.~"
            local reserved = " !*'();:@&=+$,/?%#[]"
            local utf8_and_nul = "a\0é"
            local exact = string.rep("A", 1024 * 1024)
            return http:UrlEncode(unreserved),
                http:UrlEncode(reserved),
                http:UrlEncode(utf8_and_nul),
                #http:UrlEncode(exact)
        "#,
        )
        .eval()
        .unwrap();

    // Roblox (checked on a live server) escapes "~" as %7E.
    assert_eq!(
        unreserved,
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.%7E"
    );
    assert_eq!(
        reserved,
        "%20%21%2A%27%28%29%3B%3A%40%26%3D%2B%24%2C%2F%3F%25%23%5B%5D"
    );
    assert_eq!(utf8_and_nul, "a%00%C3%A9");
    assert_eq!(exact_mib_len, 1024 * 1024);

    lua.load(
        r#"
        local http = game:GetService("HttpService")
        assert(http:UrlEncode("") == "")
        local over = string.rep("a", 1024 * 1024 + 1)
        local ok, err = pcall(function() return http:UrlEncode(over) end)
        assert(not ok and string.find(tostring(err), "1 MiB", 1, true) ~= nil)
        assert(not pcall(function() return http:UrlEncode() end))
        -- Roblox (checked) accepts a number as its text.
        assert(http:UrlEncode(123) == "123")
        assert(not pcall(function() return http:UrlEncode(true) end))
        assert(not pcall(function() return http:UrlEncode("a", "b") end))
    "#,
    )
    .exec()
    .unwrap();
}

#[test]
fn run_service_exposes_run_mode_and_session_local_rendering_and_focus_state() {
    use super::scheduler;
    use std::time::{Duration, Instant};

    let (lua, _world) = setup();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();

    lua.load(
        r#"
        local run = game:GetService("RunService")
        assert(run:IsClient() == true)
        assert(run:IsRunning() == true)
        assert(run:IsServer() == false)
        assert(run:IsStudio() == false)
        assert(run:IsEdit() == false)
        assert(run:IsRunMode() == false)
        assert(run.RunState == Enum.RunState.Running)
        assert(run.FrameNumber == 1)
        assert(not pcall(function() run.FrameNumber = 5 end))
        assert(not pcall(function() run.RunState = Enum.RunState.Stopped end))
        assert(not pcall(function() run:IsRunMode(true) end))

        assert(run:Get3dRenderingEnabled() == true)
        run:Set3dRenderingEnabled(false)
        assert(run:Get3dRenderingEnabled() == false)
        run:Set3dRenderingEnabled(true)
        assert(run:Get3dRenderingEnabled() == true)

        assert(not pcall(function() run:Set3dRenderingEnabled() end))
        assert(not pcall(function() run:Set3dRenderingEnabled(nil) end))
        assert(not pcall(function() run:Set3dRenderingEnabled(1) end))
        assert(not pcall(function() run:Set3dRenderingEnabled("false") end))
        assert(not pcall(function() run:Set3dRenderingEnabled(true, false) end))
        assert(not pcall(function() run:Get3dRenderingEnabled(true) end))

        focused_events = {}
        run.RobloxGuiFocusedChanged:Connect(function(focused)
            table.insert(focused_events, tostring(focused))
        end)
        assert(run:GetRobloxGuiFocused() == false)
        run:SetRobloxGuiFocused(true)
        run:SetRobloxGuiFocused(true)
        run:SetRobloxGuiFocused(false)
        assert(run:GetRobloxGuiFocused() == false)
        assert(not pcall(function() run:SetRobloxGuiFocused("yes") end))

        assert(run:getThrottleFramerateEnabled() == false)
        run:setThrottleFramerateEnabled(true)
        assert(run:getThrottleFramerateEnabled() == true)
        assert(not pcall(function() run:setThrottleFramerateEnabled(0) end))
    "#,
    )
    .exec()
    .unwrap();

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(50));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let events: String = lua
        .load("return table.concat(focused_events, ',')")
        .eval()
        .unwrap();
    assert_eq!(events, "true,false");
}

#[test]
fn debris_supports_local_creation_nil_noop_positive_lifetimes_and_bounds() {
    let snapshot = json!({
        "version": 1,
        "sequence": 0,
        "services": {},
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "parent": null, "properties": {}}
        ]
    });
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    world::install(&lua, &world).unwrap();
    signals::install(&lua, &world).unwrap();
    services::install(&lua, &world).unwrap();

    let other_world = fixture();
    let foreign_part = world::instance(&lua, &other_world, "part").unwrap();
    lua.globals().set("foreign_part", foreign_part).unwrap();

    lua.load(
        r#"
        local debris = game:GetService("Debris")
        assert(debris ~= nil and debris.ClassName == "Debris" and debris.Parent == game)
        assert(game.Debris == debris)

        -- nil item is a clean no-op in Roblox
        debris:AddItem(nil)
        debris:AddItem(nil, 5)
        debris:addItem(nil, 0)

        -- Invalid item and lifetime arguments raise errors
        assert(not pcall(function() debris:AddItem() end))
        assert(not pcall(function() debris:AddItem(123) end))
        assert(not pcall(function() debris:AddItem("not_an_instance") end))
        assert(not pcall(function() debris:AddItem({}) end))
        assert(not pcall(function() debris:AddItem(true) end))
        assert(not pcall(function() debris:AddItem(foreign_part, 1) end))
        assert(not pcall(function() debris:AddItem(nil, "bad") end))
        assert(not pcall(function() debris:AddItem(nil, 0/0) end))
        assert(not pcall(function() debris:AddItem(nil, math.huge) end))
        assert(not pcall(function() debris:AddItem(nil, 1, 2) end))

        default_item = Instance.new("Part", game)
        negative_item = Instance.new("Part", game)
        short_item = Instance.new("Part", game)
        pre_destroyed = Instance.new("Part", game)

        debris:AddItem(default_item)
        debris:AddItem(negative_item, -2.5)
        debris:AddItem(short_item, 0.015)
        debris:AddItem(pre_destroyed, 0.015)
        pre_destroyed:Destroy()
    "#,
    )
    .exec()
    .unwrap();

    // Immediate tick destroys negative_item, keeps default_item (10s) and short_item (15ms)
    services::tick(&lua, &world).unwrap();
    lua.load(
        r#"
        assert(negative_item.Parent == nil)
        assert(default_item.Parent == game)
        assert(short_item.Parent == game)
    "#,
    )
    .exec()
    .unwrap();

    std::thread::sleep(std::time::Duration::from_millis(25));
    services::tick(&lua, &world).unwrap();
    lua.load(
        r#"
        assert(short_item.Parent == nil)
        assert(default_item.Parent == game)
    "#,
    )
    .exec()
    .unwrap();
}

#[test]
fn starter_gui_tracks_core_gui_enabled_all_and_setcore_getcore_contracts() {
    use super::{bindables, scheduler};
    use std::time::{Duration, Instant};

    let (lua, _world) = setup();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    bindables::install(&lua, &_world).unwrap();

    let other_world = fixture();
    let foreign_bindable =
        world::create_instance(&lua, &other_world, "BindableEvent", None).unwrap();
    lua.globals()
        .set("foreign_bindable", foreign_bindable)
        .unwrap();

    lua.load(
        r#"
        local sg = game:GetService("StarterGui")
        local types = {
            Enum.CoreGuiType.PlayerList,
            Enum.CoreGuiType.Health,
            Enum.CoreGuiType.Backpack,
            Enum.CoreGuiType.Chat,
            Enum.CoreGuiType.EmotesMenu,
            Enum.CoreGuiType.Captures,
            Enum.CoreGuiType.SelfView,
        }

        core_gui_events = 0
        sg.CoreGuiChangedSignal:Connect(function(guiType, enabled)
            assert(typeof(guiType) == "EnumItem" and type(enabled) == "boolean")
            core_gui_events += 1
        end)

        -- All defaults to true
        assert(sg:GetCoreGuiEnabled(Enum.CoreGuiType.All) == true)
        for _, item in ipairs(types) do
            assert(sg:GetCoreGuiEnabled(item) == true)
        end

        -- Disabling one flag updates All to false while keeping siblings true
        sg:SetCoreGuiEnabled(Enum.CoreGuiType.Chat, false)
        assert(sg:GetCoreGuiEnabled(Enum.CoreGuiType.Chat) == false)
        assert(sg:GetCoreGuiEnabled(Enum.CoreGuiType.PlayerList) == true)
        assert(sg:GetCoreGuiEnabled(Enum.CoreGuiType.All) == false)

        -- Disabling All sets every individual flag to false
        sg:SetCoreGuiEnabled(Enum.CoreGuiType.All, false)
        for _, item in ipairs(types) do
            assert(sg:GetCoreGuiEnabled(item) == false)
        end
        assert(sg:GetCoreGuiEnabled(Enum.CoreGuiType.All) == false)

        -- Re-enabling each of the 7 individual flags restores All == true
        for idx, item in ipairs(types) do
            sg:SetCoreGuiEnabled(item, true)
            if idx < #types then
                assert(sg:GetCoreGuiEnabled(Enum.CoreGuiType.All) == false)
            end
        end
        assert(sg:GetCoreGuiEnabled(Enum.CoreGuiType.All) == true)

        -- Invalid CoreGuiType / enabled arguments rejected
        assert(not pcall(function() sg:SetCoreGuiEnabled("Chat", false) end))
        assert(not pcall(function() sg:SetCoreGuiEnabled(Enum.Material.Plastic, false) end))
        assert(not pcall(function() sg:SetCoreGuiEnabled(Enum.CoreGuiType.Chat, nil) end))
        assert(not pcall(function() sg:SetCoreGuiEnabled(Enum.CoreGuiType.Chat, 1) end))
        assert(not pcall(function() sg:GetCoreGuiEnabled("Chat") end))
        assert(not pcall(function() sg:GetCoreGuiEnabled(Enum.Material.Plastic) end))

        -- SetCore / GetCore defaults and updates
        assert(sg:GetCore("TopbarEnabled") == true)
        assert(sg:GetCore("DevConsoleVisible") == false)
        assert(sg:GetCore("ChatActive") == false)
        assert(sg:GetCore("ResetButtonCallback") == true)

        sg:SetCore("TopbarEnabled", false)
        sg:SetCore("DevConsoleVisible", true)
        sg:SetCore("ChatActive", true)
        assert(sg:GetCore("TopbarEnabled") == false)
        assert(sg:GetCore("DevConsoleVisible") == true)
        assert(sg:GetCore("ChatActive") == true)

        -- ResetButtonCallback accepts false, a live BindableEvent, and true
        sg:SetCore("ResetButtonCallback", false)
        assert(sg:GetCore("ResetButtonCallback") == false)

        reset_fired = 0
        local reset_event = Instance.new("BindableEvent")
        reset_event.Event:Connect(function() reset_fired += 1 end)
        sg:SetCore("ResetButtonCallback", reset_event)
        assert(sg:GetCore("ResetButtonCallback") == reset_event)
        sg:GetCore("ResetButtonCallback"):Fire()

        sg:SetCore("ResetButtonCallback", true)
        assert(sg:GetCore("ResetButtonCallback") == true)

        local destroyed_event = Instance.new("BindableEvent")
        destroyed_event:Destroy()
        assert(not pcall(function() sg:SetCore("ResetButtonCallback", destroyed_event) end))
        assert(not pcall(function() sg:SetCore("ResetButtonCallback", Instance.new("Part")) end))
        assert(not pcall(function() sg:SetCore("ResetButtonCallback", Instance.new("BindableFunction")) end))
        assert(not pcall(function() sg:SetCore("ResetButtonCallback", foreign_bindable) end))
        assert(not pcall(function() sg:SetCore("ResetButtonCallback", nil) end))
        assert(not pcall(function() sg:SetCore("ResetButtonCallback", "false") end))

        -- SendNotification validation and unregistered keys
        sg:SetCore("SendNotification", { Title = "Notice", Text = "Ready", Duration = 3 })
        assert(not pcall(function() sg:SetCore("SendNotification", "not_a_table") end))
        assert(not pcall(function() sg:SetCore("TopbarEnabled", "false") end))
        assert(not pcall(function() sg:SetCore("DevConsoleVisible", 1) end))
        assert(not pcall(function() sg:SetCore("ChatActive", nil) end))
        assert(not pcall(function() sg:SetCore("UnregisteredCoreKey", true) end))
        assert(not pcall(function() sg:GetCore("UnregisteredCoreKey") end))
    "#,
    )
    .exec()
    .unwrap();

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(50));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let (core_gui_events, reset_fired): (i64, i64) = lua
        .load("return core_gui_events, reset_fired")
        .eval()
        .unwrap();
    // 1 (Chat->false) + 6 (remaining 6->false on All=false) + 7 (all 7->true) = 14
    assert_eq!(core_gui_events, 14);
    assert_eq!(reset_fired, 1);
}

#[test]
fn collection_service_projected_stubs_stay_unmaterialized_across_tag_queries() {
    use crate::{engine_world_projection::ProjectionContext, engine_world_view::SharedWorldView};
    use rove_client_core::{schema::Schema, world::WorldStore};
    use std::collections::HashMap;

    let mut nodes = vec![
        json!({"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{},"collection_tags_known":true,"collection_tags":[]}),
        json!({"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{},"collection_tags_known":true,"collection_tags":[]}),
        json!({"id":"collection","class_name":"CollectionService","name":"CollectionService","parent":"game","properties":{},"collection_tags_known":true,"collection_tags":[]}),
    ];
    for idx in 0..500 {
        nodes.push(json!({
            "id": format!("part_stub_{idx}"),
            "class_name": "Part",
            "name": "Part",
            "parent": "ws",
            "properties": {},
            "collection_tags_known": true,
            "collection_tags": []
        }));
    }
    let base_snapshot = json!({
        "version": 1,
        "sequence": 1,
        "services": { "Workspace": "ws", "CollectionService": "collection" },
        "nodes": nodes
    });
    let mut store = WorldStore::from_snapshot(&base_snapshot).unwrap();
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
    let host_snapshot = json!({
        "version": 1,
        "sequence": 1,
        "services": { "Workspace": "ws", "CollectionService": "collection" },
        "nodes": []
    });
    let world = Rc::new(RefCell::new(
        World::from_snapshot(&host_snapshot, Some(&view)).unwrap(),
    ));
    let lua = Lua::new();
    world::install(&lua, &world).unwrap();
    signals::install(&lua, &world).unwrap();
    services::install(&lua, &world).unwrap();

    // Add a tagged workspace stub and a tagged detached stub via delta where
    // the worker delta omits `collection_tags` so both remain unmaterialized stubs.
    store
        .apply_delta(&json!({
            "version": 1,
            "delta": true,
            "sequence": 3,
            "actions": [
                {
                    "kind": "create",
                    "sequence": 2,
                    "node": {
                        "id": "tagged_stub",
                        "class_name": "Part",
                        "name": "TaggedStub",
                        "parent": "ws",
                        "properties": {},
                        "collection_tags": ["quest", "loot"],
                        "collection_tags_known": true
                    }
                },
                {
                    "kind": "create",
                    "sequence": 3,
                    "node": {
                        "id": "detached_stub",
                        "class_name": "Part",
                        "name": "DetachedStub",
                        "parent": null,
                        "properties": {},
                        "collection_tags": ["quest", "hidden_only"],
                        "collection_tags_known": true
                    }
                }
            ]
        }))
        .unwrap();
    let view2 = SharedWorldView::projected(store.view(), projection);
    let worker_delta = json!({
        "version": 1,
        "delta": true,
        "sequence": 3,
        "actions": [
            {
                "kind": "create",
                "sequence": 2,
                "node": {
                    "id": "tagged_stub",
                    "class_name": "Part",
                    "name": "TaggedStub",
                    "parent": "ws",
                    "properties": {},
                    "collection_tags_known": true
                }
            },
            {
                "kind": "create",
                "sequence": 3,
                "node": {
                    "id": "detached_stub",
                    "class_name": "Part",
                    "name": "DetachedStub",
                    "parent": null,
                    "properties": {},
                    "collection_tags_known": true
                }
            }
        ]
    });
    world::apply_delta_with_lua(&lua, &world, &worker_delta, Some(&view2)).unwrap();

    {
        let state = world.borrow();
        for idx in 0..500 {
            assert!(
                state.nodes.peek(&format!("part_stub_{idx}")).is_none(),
                "part_stub_{idx} must start unmaterialized"
            );
        }
        assert!(state.nodes.peek("tagged_stub").is_none());
        assert!(state.nodes.peek("detached_stub").is_none());
    }

    lua.load(
        r#"
        local cs = game:GetService("CollectionService")
        local hits = cs:GetTagged("quest")
        assert(#hits == 1 and hits[1].Name == "TaggedStub")
        assert(#cs:GetTagged("nonexistent") == 0)

        local all_tags = cs:GetAllTags()
        assert(#all_tags == 2 and all_tags[1] == "loot" and all_tags[2] == "quest")

        local target = workspace.TaggedStub
        assert(cs:HasTag(target, "quest") == true)
        assert(cs:HasTag(target, "missing") == false)
        assert(target:HasTag("loot") == true)
        local item_tags = cs:GetTags(target)
        assert(#item_tags == 2)
    "#,
    )
    .exec()
    .unwrap();

    let state = world.borrow();
    for idx in 0..500 {
        assert!(
            state.nodes.peek(&format!("part_stub_{idx}")).is_none(),
            "GetTagged/GetAllTags must NOT materialize untouched Part stub {idx}"
        );
    }
    assert!(
        state.nodes.peek("tagged_stub").is_none(),
        "Projected tag queries must keep tagged_stub unmaterialized"
    );
    assert!(
        state.nodes.peek("detached_stub").is_none(),
        "Projected tag queries must keep detached_stub unmaterialized"
    );
}

#[test]
fn log_service_tracks_message_out_in_bounded_ring_buffer_and_clears_output() {
    use super::scheduler;
    use std::time::{Duration, Instant};

    // 1. Standalone services::install setup (no scheduler / source_helpers required)
    let (lua_standalone, _world_standalone) = setup();
    lua_standalone
        .load(
            r#"
            local log = game:GetService("LogService")
            assert(log == game.LogService and log == game:FindService("LogService"))
            assert(#log:GetLogHistory() == 0)
            print("first", 42)
            warn("careful")
            local hist = log:GetLogHistory()
            assert(#hist == 2)
            -- Roblox (checked): print joins with spaces.
            assert(hist[1].message == "first 42")
            assert(hist[1].messageType == Enum.MessageType.MessageOutput)
            assert(type(hist[1].timestamp) == "number" and hist[1].timestamp > 0)
            assert(hist[2].message == "careful")
            assert(hist[2].messageType == Enum.MessageType.MessageWarning)
            log:ClearOutput()
            assert(#log:GetLogHistory() == 0)
            assert(not pcall(function() log:GetLogHistory(true) end))
            assert(not pcall(function() log:ClearOutput(1) end))
        "#,
        )
        .exec()
        .unwrap();

    // 2. Full install_bindings + scheduler setup (real source_helpers MessageOut + binary + bounds)
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    crate::rust_host::install_bindings(&lua, &world).unwrap();

    lua.load(
        r#"
        local log = game:GetService("LogService")
        local bin = string.char(255, 0, 128)
        print("alpha", 10)
        warn("beta")
        print(bin)
        firesignal(log.MessageOut, "err_msg", Enum.MessageType.MessageError)
    "#,
    )
    .exec()
    .unwrap();
    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    lua.load(
        r#"
        local log = game:GetService("LogService")
        -- Roblox (checked): print joins with spaces and drops NUL bytes.
        local bin = string.char(255, 128)
        local hist = log:GetLogHistory()
        assert(#hist == 4, "expected 4 log entries, got " .. tostring(#hist))
        -- Roblox (checked): print/warn reach MessageOut and the history once
        -- the queue runs dry, so the executor's direct firesignal lands first.
        assert(hist[1].message == "err_msg" and hist[1].messageType == Enum.MessageType.MessageError)
        assert(hist[2].message == "alpha 10" and hist[2].messageType == Enum.MessageType.MessageOutput)
        assert(hist[3].message == "beta" and hist[3].messageType == Enum.MessageType.MessageWarning)
        assert(hist[4].message == bin and hist[4].messageType == Enum.MessageType.MessageOutput)

        log:ClearOutput()
        assert(#log:GetLogHistory() == 0)

        -- 512-entry cap
        for i = 1, 550 do
            print("row_" .. tostring(i))
        end
    "#,
    )
    .exec()
    .unwrap();
    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(200));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    lua.load(
        r#"
        local log = game:GetService("LogService")
        local hist = log:GetLogHistory()
        assert(#hist == 512)
        assert(hist[1].message == "row_39")
        assert(hist[512].message == "row_550")

        -- 128 KiB byte cap
        log:ClearOutput()
        local chunk = string.rep("x", 16384)
        for i = 1, 12 do
            print(chunk)
        end
    "#,
    )
    .exec()
    .unwrap();
    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(200));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    lua.load(
        r#"
        local log = game:GetService("LogService")
        local hist = log:GetLogHistory()
        assert(#hist == 8, "12 * 16 KiB must cap at 8 entries (128 KiB), got " .. tostring(#hist))
        local total = 0
        for _, entry in ipairs(hist) do
            total += #entry.message
        end
        assert(total <= 128 * 1024)
    "#,
    )
    .exec()
    .unwrap();
}

#[test]
fn policy_service_validates_player_and_returns_client_policy_table() {
    let (lua, world) = setup();
    let other_world = fixture();
    let foreign_player = world::instance(&lua, &other_world, "player").unwrap();
    lua.globals().set("foreign_player", foreign_player).unwrap();

    let dead_snapshot = json!({
        "version": 1,
        "delta": true,
        "sequence": 2,
        "actions": [
            {"kind": "create", "sequence": 2, "node": {"id": "dead_plr", "class_name": "Player", "name": "Dead", "parent": "players", "properties": {"UserId": 99}}}
        ]
    });
    world::apply_delta_with_lua(&lua, &world, &dead_snapshot, None).unwrap();
    let dead_plr = world::instance(&lua, &world, "dead_plr").unwrap();
    lua.globals().set("dead_plr", dead_plr).unwrap();
    world::destroy_instance(&lua, &world, "dead_plr").unwrap();

    lua.load(
        r#"
        local policy = game:GetService("PolicyService")
        assert(policy ~= nil and policy.ClassName == "PolicyService" and policy.Parent == game)
        assert(game.PolicyService == policy and game:FindService("PolicyService") == policy)

        local player = game:GetService("Players"):GetPlayers()[1]
        local info = policy:GetPolicyInfoForPlayerAsync(player)
        assert(type(info) == "table")
        assert(info.AreAdsAllowed == false)
        assert(info.ArePaidRandomItemsRestricted == false)
        assert(type(info.AllowedExternalLinkReferences) == "table" and #info.AllowedExternalLinkReferences == 0)
        assert(info.IsPaidItemTradingAllowed == true)
        assert(info.IsSubjectToChinaPolicies == false)

        -- Returned table is fresh per call
        info.AreAdsAllowed = true
        table.insert(info.AllowedExternalLinkReferences, "Discord")
        local second = policy:GetPolicyInfoForPlayerAsync(player)
        assert(second.AreAdsAllowed == false and #second.AllowedExternalLinkReferences == 0)

        -- Invalid targets rejected
        assert(not pcall(function() policy:GetPolicyInfoForPlayerAsync() end))
        assert(not pcall(function() policy:GetPolicyInfoForPlayerAsync(nil) end))
        assert(not pcall(function() policy:GetPolicyInfoForPlayerAsync(42) end))
        assert(not pcall(function() policy:GetPolicyInfoForPlayerAsync("Tester") end))
        assert(not pcall(function() policy:GetPolicyInfoForPlayerAsync(game:FindFirstChild("TaggedPart")) end))
        assert(not pcall(function() policy:GetPolicyInfoForPlayerAsync(foreign_player) end))
        assert(not pcall(function() policy:GetPolicyInfoForPlayerAsync(dead_plr) end))
        assert(not pcall(function() policy:GetPolicyInfoForPlayerAsync(player, true) end))
    "#,
    )
    .exec()
    .unwrap();
}

#[test]
fn user_service_resolves_present_players_deduplicates_and_enforces_bounds() {
    let snapshot = json!({
        "version": 1,
        "sequence": 1,
        "services": { "Players": "players" },
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "parent": null, "properties": {}, "server_owned": true},
            {"id": "players", "class_name": "Players", "name": "Players", "parent": "game", "properties": {}, "server_owned": true},
            {"id": "p1", "class_name": "Player", "name": "Builder", "parent": "players", "properties": {"UserId": 101, "DisplayName": "MasterBuilder", "HasVerifiedBadge": true}, "server_owned": true},
            {"id": "p2", "class_name": "Player", "name": "GuestUser", "parent": "players", "properties": {"UserId": 202}, "server_owned": true},
            {"id": "p_dead", "class_name": "Player", "name": "LeftGame", "parent": null, "destroyed": true, "properties": {"UserId": 303}, "server_owned": true}
        ]
    });
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    world::install(&lua, &world).unwrap();
    signals::install(&lua, &world).unwrap();
    services::install(&lua, &world).unwrap();

    lua.load(
        r#"
        local us = game:GetService("UserService")
        assert(us ~= nil and us.ClassName == "UserService" and us.Parent == game)
        assert(game.UserService == us and game:FindService("UserService") == us)

        -- Resolves matching players in Players, deduplicates, and omits unknown/destroyed IDs honestly
        local infos = us:GetUserInfosByUserIdsAsync({202, 999999, 101, 202, 303, 0})
        assert(#infos == 2)
        assert(infos[1].Id == 202 and infos[1].Username == "GuestUser" and infos[1].DisplayName == "GuestUser" and infos[1].HasVerifiedBadge == false)
        assert(infos[2].Id == 101 and infos[2].Username == "Builder" and infos[2].DisplayName == "MasterBuilder" and infos[2].HasVerifiedBadge == true)

        -- Unknown IDs and empty input return {}
        assert(#us:GetUserInfosByUserIdsAsync({888888, 777777}) == 0)
        assert(#us:GetUserInfosByUserIdsAsync({}) == 0)

        -- Exactly 200 IDs allowed; 201 rejected
        local max_ids = {}
        for i = 1, 200 do max_ids[i] = i end
        local max_res = us:GetUserInfosByUserIdsAsync(max_ids)
        assert(#max_res == 1 and max_res[1].Id == 101)
        max_ids[201] = 201
        assert(not pcall(function() us:GetUserInfosByUserIdsAsync(max_ids) end))

        -- Invalid types / negative / float / non-array keys rejected
        assert(not pcall(function() us:GetUserInfosByUserIdsAsync() end))
        assert(not pcall(function() us:GetUserInfosByUserIdsAsync(101) end))
        assert(not pcall(function() us:GetUserInfosByUserIdsAsync({-1}) end))
        assert(not pcall(function() us:GetUserInfosByUserIdsAsync({1.5}) end))
        assert(not pcall(function() us:GetUserInfosByUserIdsAsync({math.huge}) end))
        assert(not pcall(function() us:GetUserInfosByUserIdsAsync({0/0}) end))
        assert(not pcall(function() us:GetUserInfosByUserIdsAsync({"101"}) end))
        assert(not pcall(function() us:GetUserInfosByUserIdsAsync({id = 101}) end))
        assert(not pcall(function() us:GetUserInfosByUserIdsAsync({[1] = 101, [3] = 202}) end))
        assert(not pcall(function() us:GetUserInfosByUserIdsAsync({101}, true) end))
    "#,
    )
    .exec()
    .unwrap();
}

#[test]
fn gui_service_exposes_properties_selection_and_menu_signals() {
    use super::scheduler;
    use std::time::{Duration, Instant};

    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    crate::rust_host::install_bindings(&lua, &world).unwrap();

    let other_world = fixture();
    let foreign_frame = world::create_instance(&lua, &other_world, "Frame", None).unwrap();
    lua.globals().set("foreign_frame", foreign_frame).unwrap();

    lua.load(
        r#"
        local gs = game:GetService("GuiService")
        assert(gs ~= nil and gs.ClassName == "GuiService" and gs.Parent == game)

        -- Defaults match Roblox client defaults even when gui::install is active
        assert(gs.MenuIsOpen == false)
        assert(gs.PreferredTransparency == 1.0)
        assert(gs.ReducedMotionEnabled == false)
        assert(gs.AutoSelectGuiEnabled == true)
        assert(gs.GuiNavigationEnabled == true)
        assert(gs.SelectedObject == nil)

        -- Read-only properties reject direct script assignment
        assert(not pcall(function() gs.MenuIsOpen = true end))
        assert(not pcall(function() gs.PreferredTransparency = 0.5 end))
        assert(not pcall(function() gs.ReducedMotionEnabled = true end))

        -- Writable navigation booleans & SelectedObject
        changed_props = {}
        gs.Changed:Connect(function(prop)
            table.insert(changed_props, prop)
        end)
        gs.AutoSelectGuiEnabled = false
        gs.GuiNavigationEnabled = false
        assert(gs.AutoSelectGuiEnabled == false)
        assert(gs.GuiNavigationEnabled == false)
        -- Roblox (checked with oc-luau): bool properties take any value by truthiness;
        -- writing 1 or "no" would set them to true, so no failing write is checked here.

        local screen = Instance.new("ScreenGui", game)
        local button = Instance.new("TextButton", screen)
        gs.SelectedObject = button
        assert(gs.SelectedObject == button)
        assert(not pcall(function() gs.SelectedObject = Instance.new("Part") end))
        assert(not pcall(function() gs.SelectedObject = Instance.new("Folder") end))
        assert(not pcall(function() gs.SelectedObject = foreign_frame end))
        assert(not pcall(function() gs.SelectedObject = "button" end))

        -- Destroying the selected GuiObject clears SelectedObject to nil
        button:Destroy()
        assert(gs.SelectedObject == nil)
        assert(not pcall(function() gs.SelectedObject = button end))

        local frame = Instance.new("Frame", screen)
        gs.SelectedObject = frame
        assert(gs.SelectedObject == frame)
        gs.SelectedObject = nil
        assert(gs.SelectedObject == nil)

        -- SetMenuIsOpen fires MenuOpened and MenuClosed on transitions
        menu_events = {}
        gs.MenuOpened:Connect(function() table.insert(menu_events, "opened") end)
        gs.MenuClosed:Connect(function() table.insert(menu_events, "closed") end)

        gs:SetMenuIsOpen(true)
        assert(gs.MenuIsOpen == true)
        gs:SetMenuIsOpen(true, "InGameMenu") -- idempotent when already open
        gs:SetMenuIsOpen(false, "InGameMenu")
        assert(gs.MenuIsOpen == false)
        gs:SetMenuIsOpen(false) -- idempotent when already closed

        assert(not pcall(function() gs:SetMenuIsOpen() end))
        assert(not pcall(function() gs:SetMenuIsOpen("true") end))
        assert(not pcall(function() gs:SetMenuIsOpen(true, 123) end))
        assert(not pcall(function() gs:SetMenuIsOpen(true, "a", "b") end))
    "#,
    )
    .exec()
    .unwrap();

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let (menu_events, changed_props): (String, String) = lua
        .load("return table.concat(menu_events, ','), table.concat(changed_props, ',')")
        .eval()
        .unwrap();
    assert_eq!(menu_events, "opened,closed");
    assert_eq!(
        changed_props,
        "AutoSelectGuiEnabled,GuiNavigationEnabled,SelectedObject,SelectedObject,SelectedObject,MenuIsOpen,MenuIsOpen"
    );
}

#[test]
fn context_action_service_binds_prioritizes_manages_buttons_and_enforces_bounds() {
    use super::scheduler;
    use std::time::{Duration, Instant};

    let snapshot = json!({
        "version": 1,
        "sequence": 1,
        "input_capabilities": {"KeyboardEnabled": true, "MouseEnabled": true},
        "services": {
            "UserInputService": "uis",
            "VirtualInputManager": "vim"
        },
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "parent": null, "properties": {}, "server_owned": true},
            {"id": "uis", "class_name": "UserInputService", "name": "UserInputService", "parent": "game", "properties": {}, "server_owned": true},
            {"id": "vim", "class_name": "VirtualInputManager", "name": "VirtualInputManager", "parent": "game", "properties": {}, "server_owned": true}
        ]
    });
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    crate::rust_host::install_bindings(&lua, &world).unwrap();

    lua.load(
        r#"
        local cas = game:GetService("ContextActionService")
        assert(cas ~= nil and cas.ClassName == "ContextActionService" and cas.Parent == game)
        assert(game.ContextActionService == cas and game:FindService("ContextActionService") == cas)

        -- LocalToolEquipped / LocalToolUnequipped signals exist and reject writes
        tool_events = {}
        local eq_conn = cas.LocalToolEquipped:Connect(function(tool)
            table.insert(tool_events, "eq:" .. tool.Name)
        end)
        local uneq_conn = cas.LocalToolUnequipped:Connect(function(tool)
            table.insert(tool_events, "uneq:" .. tool.Name)
        end)
        assert(eq_conn.Connected and uneq_conn.Connected)
        assert(not pcall(function() cas.LocalToolEquipped = true end))
        assert(not pcall(function() cas.LocalToolUnequipped = false end))
        local sword = Instance.new("Tool")
        sword.Name = "Sword"
        firesignal(cas.LocalToolEquipped, sword)
        firesignal(cas.LocalToolUnequipped, sword)

        -- Unbound GetBoundActionInfo returns empty table {}, GetButton returns nil
        local unbound_info = cas:GetBoundActionInfo("missing")
        assert(type(unbound_info) == "table" and next(unbound_info) == nil)
        assert(cas:GetButton("missing") == nil)

        -- BindAction (default priority 2000) & BindActionAtPriority
        dispatch_order = {}
        cas:BindAction(
            "sprint",
            function(name, state, input)
                table.insert(dispatch_order, name .. ":" .. state.Name .. ":" .. input.KeyCode.Name)
                return Enum.ContextActionResult.Pass
            end,
            true,
            Enum.KeyCode.LeftShift,
            Enum.UserInputType.MouseButton2
        )
        cas:BindActionAtPriority(
            "override_sprint",
            function(name, state, input)
                table.insert(dispatch_order, name .. ":" .. state.Name)
                return Enum.ContextActionResult.Sink
            end,
            false,
            Enum.ContextActionPriority.High.Value,
            Enum.KeyCode.LeftShift
        )

        local info = cas:GetBoundActionInfo("sprint")
        assert(info.createTouchButton == true)
        assert(info.priorityLevel == 2000)
        assert(#info.inputTypes == 2)
        assert(info.inputTypes[1] == Enum.KeyCode.LeftShift)
        assert(info.inputTypes[2] == Enum.UserInputType.MouseButton2)
        assert(info.title == nil and info.description == nil and info.image == nil and info.position == nil)

        -- Metadata setters & GetButton creation/sync
        local pos = UDim2.new(0.5, -24, 0.8, 12)
        cas:SetTitle("sprint", "Run")
        cas:SetDescription("sprint", "Hold to sprint")
        cas:SetImage("sprint", "rbxassetid://12345")
        cas:SetPosition("sprint", pos)

        local updated_info = cas:GetBoundActionInfo("sprint")
        assert(updated_info.title == "Run")
        assert(updated_info.description == "Hold to sprint")
        assert(updated_info.image == "rbxassetid://12345")
        assert(updated_info.position == pos)

        local all_info = cas:GetAllBoundActionInfo()
        assert(all_info.sprint ~= nil and all_info.sprint.priorityLevel == 2000 and all_info.sprint.title == "Run")
        assert(all_info.override_sprint ~= nil and all_info.override_sprint.priorityLevel == 3000 and all_info.override_sprint.createTouchButton == false)
        assert(cas:GetButton("override_sprint") == nil)

        local btn = cas:GetButton("sprint")
        assert(btn ~= nil and btn.ClassName == "ImageButton" and btn.Name == "ContextActionButton")
        assert(cas:GetButton("sprint") == btn)
        assert(btn.Image == "rbxassetid://12345")
        assert(btn.Position == pos)

        -- Live updates to SetImage / SetPosition propagate to the created button
        local next_pos = UDim2.fromOffset(100, 200)
        cas:SetImage("sprint", "rbxassetid://67890")
        cas:SetPosition("sprint", next_pos)
        assert(btn.Image == "rbxassetid://67890" and btn.Position == next_pos)

        -- Priority dispatch via VirtualInputManager (3000 sinks before 2000)
        local vim = game:GetService("VirtualInputManager")
        vim:SendKeyEvent(true, Enum.KeyCode.LeftShift, false, nil)
        vim:SendKeyEvent(false, Enum.KeyCode.LeftShift, false, nil)
    "#,
    )
    .exec()
    .unwrap();

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    lua.load(
        r#"
        assert(table.concat(tool_events, ",") == "eq:Sword,uneq:Sword")
        assert(table.concat(dispatch_order, ",") == "override_sprint:Begin,override_sprint:End")

        local cas = game:GetService("ContextActionService")
        local btn = cas:GetButton("sprint")
        local parent_gui = Instance.new("ScreenGui", game)
        btn.Parent = parent_gui
        btn_destroying = 0
        btn.Destroying:Connect(function() btn_destroying += 1 end)

        -- Rebinding existing action with createTouchButton = false cleans up touch button
        cas:BindAction("sprint", function() end, false, Enum.KeyCode.LeftControl)
        assert(btn.Parent == nil)
        assert(cas:GetButton("sprint") == nil)
        local rebound_info = cas:GetBoundActionInfo("sprint")
        assert(rebound_info.createTouchButton == false and rebound_info.title == nil)
        assert(#rebound_info.inputTypes == 1 and rebound_info.inputTypes[1] == Enum.KeyCode.LeftControl)

        -- UnbindAction destroys touch button of a touch-enabled action
        cas:BindAction("jump_touch", function() end, true, Enum.KeyCode.Space)
        local jump_btn = cas:GetButton("jump_touch")
        jump_btn.Parent = parent_gui
        jump_destroying = 0
        jump_btn.Destroying:Connect(function() jump_destroying += 1 end)
        cas:UnbindAction("jump_touch")
        assert(jump_btn.Parent == nil)
        assert(next(cas:GetBoundActionInfo("jump_touch")) == nil)

        -- UnbindAllActions clears all actions & destroys touch buttons
        cas:BindAction("crouch", function() end, true, Enum.KeyCode.C)
        local crouch_btn = cas:GetButton("crouch")
        crouch_btn.Parent = parent_gui
        cas:UnbindAllActions()
        assert(crouch_btn.Parent == nil)
        assert(next(cas:GetAllBoundActionInfo()) == nil)

        -- 256 action bound limit & 64 inputType bound limit
        for i = 1, 256 do
            cas:BindAction("act_" .. tostring(i), function() end, false, Enum.KeyCode.E)
        end
        assert(not pcall(function()
            cas:BindAction("act_257", function() end, false, Enum.KeyCode.E)
        end))
        -- Rebinding an existing action at full capacity succeeds
        cas:BindActionAtPriority("act_256", function() end, false, 1500, Enum.KeyCode.Q)
        assert(cas:GetBoundActionInfo("act_256").priorityLevel == 1500)
        cas:UnbindAllActions()

        local many_inputs = {}
        for i = 1, 64 do
            many_inputs[i] = Enum.KeyCode.E
        end
        cas:BindAction("max_inputs", function() end, false, table.unpack(many_inputs))
        assert(#cas:GetBoundActionInfo("max_inputs").inputTypes == 64)
        many_inputs[65] = Enum.KeyCode.E
        assert(not pcall(function()
            cas:BindAction("too_many_inputs", function() end, false, table.unpack(many_inputs))
        end))
        cas:UnbindAllActions()

        -- Argument validation
        assert(not pcall(function() cas:BindAction("", function() end, false) end))
        assert(not pcall(function() cas:BindAction(string.rep("a", 257), function() end, false) end))
        assert(not pcall(function() cas:BindAction("bad_cb", "not_fn", false) end))
        -- Roblox (checked): createTouchButton and priorityLevel are reflection
        -- casts, so a number is a bool and 1.5 an int; strings are hotkeys.
        assert(pcall(function() cas:BindAction("num_touch", function() end, 1) end))
        assert(pcall(function() cas:BindActionAtPriority("frac_prio", function() end, false, 1.5) end))
        assert(cas:GetBoundActionInfo("frac_prio").priorityLevel == 1)
        cas:BindAction("str_hotkey", function() end, false, "On", Enum.KeyCode.Q, Enum.UserInputType.Touch, Enum.PlayerActions.CharacterJump)
        local hotkeys = cas:GetBoundActionInfo("str_hotkey").inputTypes
        assert(hotkeys[1] == "On" and hotkeys[2] == Enum.KeyCode.Q and hotkeys[3] == Enum.UserInputType.Touch
            and hotkeys[4] == Enum.PlayerActions.CharacterJump)
        local function message(f) local ok, err = pcall(f) assert(not ok) return err end
        local invalid = "ContextActionService:BindAction called with an invalid hotkey (should be either Enum.KeyCode, Enum.UserInputType or string)"
        assert(message(function() cas:BindAction("bad_enum", function() end, false, Enum.Material.Plastic) end) == invalid)
        assert(message(function() cas:BindAction("bad_num", function() end, false, 42) end) == invalid)
        assert(message(function() cas:BindAction("bad_nil", function() end, false, Enum.KeyCode.A, nil) end) == invalid)
        assert(message(function() cas:BindActionAtPriority("bad_mix", function() end, false, 1, "x", {}) end) == invalid)
        assert(message(function() cas:BindAction("", function() end, false) end)
            == "ContextActionService:BindAction called with an empty actionName")
        assert(message(function() cas:BindAction("a", nil, false) end) == "Argument 2 missing or nil")
        assert(message(function() cas:BindAction("a", "print", false) end) == "Unable to cast string to Function")
        assert(message(function() cas:BindAction("a", print) end) == "Argument 3 missing or nil")
        assert(message(function() cas:BindAction("a", print, {}) end) == "Unable to cast Array to bool")
        assert(message(function() cas:BindAction(nil, print, false) end) == "Argument 1 missing or nil")
        assert(message(function() cas:BindActionAtPriority("a", print, false, "x") end) == "Unable to cast string to int")
        cas:UnbindAllActions()
        assert(message(function() cas:SetPosition("a", Vector2.new(1, 2)) end) == "Unable to cast Vector2 to UDim2")
        -- Roblox (checked on a server): string arguments are reflection casts. nil is
        -- "Argument N missing or nil", numbers become text, other values are coerced with a
        -- warning, extra arguments are ignored; Brookhaven calls UnbindAction with extras.
        assert(pcall(function() cas:SetTitle("a", 123) end))
        assert(message(function() cas:SetTitle("a") end) == "Argument 2 missing or nil")
        assert(message(function() cas:UnbindAction() end) == "Argument 1 missing or nil")
        assert(message(function() cas:UnbindAction(nil) end) == "Argument 1 missing or nil")
        assert(message(function() cas:GetBoundActionInfo() end) == "Argument 1 missing or nil")
        assert(message(function() cas:GetButton(nil) end) == "Argument 1 missing or nil")
        cas:BindAction("5", function() end, false, Enum.KeyCode.E)
        cas:BindAction("extra", function() end, false, Enum.KeyCode.E)
        assert(cas:GetBoundActionInfo(5).priorityLevel ~= nil)
        cas:UnbindAction(5)
        assert(next(cas:GetBoundActionInfo("5")) == nil)
        cas:UnbindAction("extra", 1, {})
        assert(next(cas:GetBoundActionInfo("extra")) == nil)
        cas:UnbindAction({})
        cas:UnbindAction(true)
        assert(next(cas:GetBoundActionInfo({})) == nil)
        assert(cas:GetButton({}) == nil)
        cas:UnbindAllActions(1, 2)
        assert(next(cas:GetAllBoundActionInfo(1)) == nil)
    "#,
    )
    .exec()
    .unwrap();

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let (btn_destroying, jump_destroying): (i64, i64) = lua
        .load("return btn_destroying, jump_destroying")
        .eval()
        .unwrap();
    assert_eq!(btn_destroying, 1);
    assert_eq!(jump_destroying, 1);
}

#[test]
fn selection_service_manages_live_instances_fires_signal_and_keeps_stubs_unmaterialized() {
    use super::scheduler;
    use crate::{engine_world_projection::ProjectionContext, engine_world_view::SharedWorldView};
    use rove_client_core::{schema::Schema, world::WorldStore};
    use std::{
        collections::HashMap,
        time::{Duration, Instant},
    };

    let mut nodes = vec![
        json!({"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{}}),
        json!({"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{}}),
        json!({"id":"p1","class_name":"Part","name":"Alpha","parent":"ws","properties":{}}),
        json!({"id":"p2","class_name":"Part","name":"Beta","parent":"ws","properties":{}}),
        json!({"id":"p3","class_name":"Part","name":"Gamma","parent":"ws","properties":{}}),
    ];
    for idx in 0..150 {
        nodes.push(json!({
            "id": format!("bg_stub_{idx}"),
            "class_name": "Part",
            "name": "BgPart",
            "parent": "ws",
            "properties": {}
        }));
    }
    let base_snapshot = json!({
        "version": 1,
        "sequence": 1,
        "services": { "Workspace": "ws" },
        "nodes": nodes
    });
    let store = WorldStore::from_snapshot(&base_snapshot).unwrap();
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
    let view = SharedWorldView::projected(store.view(), projection);
    let host_snapshot = json!({
        "version": 1,
        "sequence": 1,
        "services": { "Workspace": "ws" },
        "nodes": []
    });
    let world = Rc::new(RefCell::new(
        World::from_snapshot(&host_snapshot, Some(&view)).unwrap(),
    ));
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    world::install(&lua, &world).unwrap();
    signals::install(&lua, &world).unwrap();
    services::install(&lua, &world).unwrap();

    let other_world = fixture();
    let foreign_part = world::instance(&lua, &other_world, "part").unwrap();
    lua.globals().set("foreign_part", foreign_part).unwrap();

    lua.load(
        r#"
        local sel = game:GetService("Selection")
        assert(sel ~= nil and sel.ClassName == "Selection" and sel.Parent == game)
        assert(game.Selection == sel and game:FindService("Selection") == sel)
        assert(not pcall(function() sel.SelectionChanged = true end))

        selection_changes = 0
        sel.SelectionChanged:Connect(function()
            selection_changes += 1
        end)

        assert(#sel:Get() == 0)

        local a = workspace:FindFirstChild("Alpha")
        local b = workspace:FindFirstChild("Beta")
        local c = workspace:FindFirstChild("Gamma")

        -- Set deduplicates in order and fires SelectionChanged
        sel:Set({b, a, b})
        local got = sel:Get()
        assert(#got == 2 and got[1] == b and got[2] == a)

        -- Setting identical deduplicated order is a no-op (does not fire signal)
        sel:Set({b, b, a})

        -- Reordering changes effective selection and fires SelectionChanged
        sel:Set({a, b})
        got = sel:Get()
        assert(#got == 2 and got[1] == a and got[2] == b)

        -- Add appends unseen live instances in order
        sel:Add({b, c, a, c})
        got = sel:Get()
        assert(#got == 3 and got[1] == a and got[2] == b and got[3] == c)
        sel:Add({a, b}) -- already present -> no signal

        -- Remove drops matching instances and preserves order
        sel:Remove({b})
        got = sel:Get()
        assert(#got == 2 and got[1] == a and got[2] == c)
        sel:Remove({b}) -- already absent -> no signal

        -- Destroying a selected local instance filters it out of Selection:Get()
        local temp = Instance.new("Folder", game)
        sel:Add({temp})
        assert(#sel:Get() == 3)
        temp:Destroy()
        got = sel:Get()
        assert(#got == 2 and got[1] == a and got[2] == c)

        -- Validation & 4,096 bound
        assert(not pcall(function() sel:Get(true) end))
        assert(not pcall(function() sel:Set() end))
        assert(not pcall(function() sel:Set("bad") end))
        assert(not pcall(function() sel:Set({123}) end))
        assert(not pcall(function() sel:Set({foreign_part}) end))
        assert(not pcall(function() sel:Set({key = a}) end))
        assert(not pcall(function() sel:Set({[1] = a, [3] = c}) end))
        assert(not pcall(function() sel:Add(a) end))
        assert(not pcall(function() sel:Remove(a) end))

        local many = {}
        for i = 1, 4096 do
            many[i] = Instance.new("Folder")
        end
        sel:Set(many)
        assert(#sel:Get() == 4096)
        local extra = Instance.new("Folder")
        assert(not pcall(function() sel:Add({extra}) end))
        assert(#sel:Get() == 4096)
        many[4097] = extra
        assert(not pcall(function() sel:Set(many) end))
        sel:Set({})
        assert(#sel:Get() == 0)
    "#,
    )
    .exec()
    .unwrap();

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let changes: i64 = lua.load("return selection_changes").eval().unwrap();
    // 1: Set({b,a,b}), 2: Set({a,b}), 3: Add({b,c,a,c}), 4: Remove({b}), 5: Add({temp}), 6: Set(4096), 7: Set({})
    assert_eq!(changes, 7);

    // Projected stubs remain completely unmaterialized across all Selection operations!
    let state = world.borrow();
    for idx in 0..150 {
        assert!(
            state.nodes.peek(&format!("bg_stub_{idx}")).is_none(),
            "Selection operations must not materialize bg_stub_{idx}"
        );
    }
    assert!(state.nodes.peek("p1").is_none(), "p1 stub must stay unmaterialized");
    assert!(state.nodes.peek("p2").is_none(), "p2 stub must stay unmaterialized");
    assert!(state.nodes.peek("p3").is_none(), "p3 stub must stay unmaterialized");
}

#[test]
fn sound_service_exposes_client_local_properties_and_plays_local_sound_cleanly() {
    use super::scheduler;
    use std::time::{Duration, Instant};

    // 1. Standalone setup() check (without playback::install)
    let (lua_standalone, world_standalone) = setup();
    let sched_standalone = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua_standalone, &sched_standalone).unwrap();
    lua_standalone
        .load(
            r#"
            local ss = game:GetService("SoundService")
            assert(ss.AmbientReverb == Enum.ReverbType.NoReverb)
            assert(math.abs(ss.DistanceFactor - 3.33) < 1e-9)
            assert(ss.DopplerScale == 1.0)
            assert(ss.RolloffScale == 1.0)
            assert(ss.RespectFilteringEnabled == true)

            local snd = Instance.new("Sound", game)
            snd.SoundId = "rbxassetid://9090"
            standalone_played = {}
            snd.Played:Connect(function(id) table.insert(standalone_played, id) end)
            assert(snd.IsPlaying == false)
            ss:PlayLocalSound(snd)
            assert(snd.IsPlaying == true and snd.Playing == true)
        "#,
        )
        .exec()
        .unwrap();
    let report = scheduler::step(
        &lua_standalone,
        &sched_standalone,
        Instant::now(),
        Duration::from_millis(50),
    );
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(
        lua_standalone
            .load("return table.concat(standalone_played, ',')")
            .eval::<String>()
            .unwrap(),
        "rbxassetid://9090"
    );
    let _ = world_standalone;

    // 2. Full install_bindings check (with playback::install + mutation isolation)
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    crate::rust_host::install_bindings(&lua, &world).unwrap();

    let other_world = fixture();
    let foreign_sound = world::create_instance(&lua, &other_world, "Sound", None).unwrap();
    lua.globals().set("foreign_sound", foreign_sound).unwrap();

    lua.load(
        r#"
        ss = game:GetService("SoundService")
        snd = Instance.new("Sound", game)
        snd.SoundId = "rbxassetid://1848354536"
        dead_snd = Instance.new("Sound", game)
        dead_snd:Destroy()
    "#,
    )
    .exec()
    .unwrap();

    let baseline_mutations = world
        .borrow()
        .effects
        .get("mutations")
        .and_then(|m| m.as_array())
        .map_or(0, Vec::len);

    lua.load(
        r#"
        assert(ss == game.SoundService and ss == game:FindService("SoundService"))
        assert(ss.AmbientReverb == Enum.ReverbType.NoReverb)
        assert(math.abs(ss.DistanceFactor - 3.33) < 1e-9)
        assert(ss.DopplerScale == 1.0)
        assert(ss.RolloffScale == 1.0)
        assert(ss.RespectFilteringEnabled == true)

        ss_changed = {}
        ss.Changed:Connect(function(prop) table.insert(ss_changed, prop) end)

        ss.AmbientReverb = Enum.ReverbType.ConcertHall
        ss.DistanceFactor = 10.5
        ss.DopplerScale = 0.0
        ss.RolloffScale = 2.25
        ss.RespectFilteringEnabled = false

        assert(ss.AmbientReverb == Enum.ReverbType.ConcertHall)
        assert(ss.DistanceFactor == 10.5)
        assert(ss.DopplerScale == 0.0)
        assert(ss.RolloffScale == 2.25)
        assert(ss.RespectFilteringEnabled == false)

        -- Validation rejects invalid values
        assert(not pcall(function() ss.AmbientReverb = Enum.Material.Plastic end))
        -- Roblox (checked with oc-luau): enum properties also take the item's name.
        ss.AmbientReverb = "ConcertHall"
        assert(ss.AmbientReverb == Enum.ReverbType.ConcertHall)
        assert(not pcall(function() ss.DistanceFactor = 0 end))
        assert(not pcall(function() ss.DistanceFactor = -1 end))
        assert(not pcall(function() ss.DistanceFactor = 0/0 end))
        assert(not pcall(function() ss.DistanceFactor = math.huge end))
        assert(not pcall(function() ss.DopplerScale = -0.01 end))
        assert(not pcall(function() ss.DopplerScale = math.huge end))
        assert(not pcall(function() ss.RolloffScale = -1 end))
        assert(not pcall(function() ss.RolloffScale = 0/0 end))
        -- Roblox (checked with oc-luau): bool properties take any value by truthiness.
        ss.RespectFilteringEnabled = nil
        assert(ss.RespectFilteringEnabled == false)

        played_ids = {}
        snd.Played:Connect(function(uri) table.insert(played_ids, uri) end)
        assert(snd.IsPlaying == false)
        ss:PlayLocalSound(snd)
        assert(snd.IsPlaying == true and snd.Playing == true)

        assert(not pcall(function() ss:PlayLocalSound() end))
        assert(not pcall(function() ss:PlayLocalSound(nil) end))
        assert(not pcall(function() ss:PlayLocalSound(game:FindFirstChild("TaggedPart")) end))
        assert(not pcall(function() ss:PlayLocalSound(dead_snd) end))
        assert(not pcall(function() ss:PlayLocalSound(foreign_sound) end))
        assert(not pcall(function() ss:PlayLocalSound(snd, true) end))
    "#,
    )
    .exec()
    .unwrap();

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let (changed_str, played_str): (String, String) = lua
        .load("return table.concat(ss_changed, ','), table.concat(played_ids, ',')")
        .eval()
        .unwrap();
    assert_eq!(
        changed_str,
        "AmbientReverb,DistanceFactor,DopplerScale,RolloffScale,RespectFilteringEnabled"
    );
    assert_eq!(played_str, "rbxassetid://1848354536");

    // Zero network/replication mutations fabricated by client-local SoundService props or PlayLocalSound
    let after_mutations = world
        .borrow()
        .effects
        .get("mutations")
        .and_then(|m| m.as_array())
        .map_or(0, Vec::len);
    assert_eq!(after_mutations, baseline_mutations);
    assert!(world.borrow().effects.get("remote_server_events").is_none());
}

#[test]
fn render_steps_bind_and_unbind_keep_projected_run_service_unmaterialized() {
    use super::{render_steps, scheduler};
    use crate::{engine_world_projection::ProjectionContext, engine_world_view::SharedWorldView};
    use rove_client_core::{schema::Schema, world::WorldStore};
    use std::{
        collections::HashMap,
        time::{Duration, Instant},
    };

    let base_snapshot = json!({
        "version": 1,
        "sequence": 1,
        "services": { "RunService": "run" },
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "parent": null, "properties": {}},
            {"id": "run", "class_name": "RunService", "name": "RunService", "parent": "game", "properties": {}}
        ]
    });
    let store = WorldStore::from_snapshot(&base_snapshot).unwrap();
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
    let view = SharedWorldView::projected(store.view(), projection);
    let host_snapshot = json!({
        "version": 1,
        "sequence": 1,
        "services": { "RunService": "run" },
        "nodes": []
    });
    let world = Rc::new(RefCell::new(
        World::from_snapshot(&host_snapshot, Some(&view)).unwrap(),
    ));
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    world::install(&lua, &world).unwrap();
    signals::install(&lua, &world).unwrap();
    services::install(&lua, &world).unwrap();
    render_steps::install(&lua, &world).unwrap();

    lua.load(
        r#"
        step_log = {}
        local run = game:GetService("RunService")
        run:BindToRenderStep("second", 200, function(dt) table.insert(step_log, "second") end)
        run:BindToRenderStep("first", 100, function(dt) table.insert(step_log, "first") end)
    "#,
    )
    .exec()
    .unwrap();

    assert!(
        world.borrow().nodes.peek("run").is_none(),
        "BindToRenderStep must not materialize projected RunService stub"
    );

    render_steps::replay(&lua, 1.0 / 60.0).unwrap();
    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(50));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    lua.load(
        r#"
        assert(table.concat(step_log, ",") == "first,second")
        local run = game:GetService("RunService")
        run:UnbindFromRenderStep("first")
        run:UnbindAllRenderSteps()
    "#,
    )
    .exec()
    .unwrap();

    assert!(
        world.borrow().nodes.peek("run").is_none(),
        "UnbindFromRenderStep must not materialize projected RunService stub"
    );
}

#[test]
fn teleport_service_auto_provisions_records_bounded_requests_options_settings_gui_and_fires_on_teleport() {
    use super::scheduler;
    use std::time::{Duration, Instant};

    let snapshot = json!({
        "version": 1,
        "sequence": 1,
        "local_player": "local_plr",
        "services": { "Players": "players" },
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "parent": null, "properties": {}, "server_owned": true},
            {"id": "players", "class_name": "Players", "name": "Players", "parent": "game", "properties": {}, "server_owned": true},
            {"id": "local_plr", "class_name": "Player", "name": "Hero", "parent": "players", "properties": {"UserId": 101}, "server_owned": true},
            {"id": "party_plr", "class_name": "Player", "name": "Buddy", "parent": "players", "properties": {"UserId": 202}, "server_owned": true}
        ]
    });
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    crate::rust_host::install_bindings(&lua, &world).unwrap();

    let other_world = fixture();
    let foreign_player = world::instance(&lua, &other_world, "player").unwrap();
    let foreign_part = world::instance(&lua, &other_world, "part").unwrap();
    lua.globals().set("foreign_player", foreign_player).unwrap();
    lua.globals().set("foreign_part", foreign_part).unwrap();

    lua.load(
        r#"
        local ts = game:GetService("TeleportService")
        assert(ts ~= nil and ts.ClassName == "TeleportService" and ts.Parent == game)
        assert(game.TeleportService == ts and game:FindService("TeleportService") == ts)
        assert(not pcall(function() ts.TeleportInitFailed = true end))
        assert(not pcall(function() ts.LocalPlayerArrivedFromTeleport = false end))

        local players = game:GetService("Players")
        local lp = players.LocalPlayer
        local buddy = players:FindFirstChild("Buddy")
        assert(not pcall(function() lp.OnTeleport = true end))

        on_teleport_log = {}
        lp.OnTeleport:Connect(function(state, placeId, spawnName)
            table.insert(on_teleport_log, state.Name .. ":" .. tostring(placeId) .. ":" .. tostring(spawnName))
        end)

        -- Initial local teleport data and GUI are nil
        assert(ts:GetLocalPlayerTeleportData() == nil)
        assert(ts:GetTeleportGui() == nil)

        -- SetTeleportGui / GetTeleportGui lifecycle
        local gui = Instance.new("ScreenGui", game)
        ts:SetTeleportGui(gui)
        assert(ts:GetTeleportGui() == gui)
        ts:SetTeleportGui(nil)
        assert(ts:GetTeleportGui() == nil)
        local temp_gui = Instance.new("ScreenGui", game)
        ts:SetTeleportGui(temp_gui)
        temp_gui:Destroy()
        assert(ts:GetTeleportGui() == nil)
        assert(not pcall(function() ts:SetTeleportGui(temp_gui) end))
        assert(not pcall(function() ts:SetTeleportGui(foreign_part) end))
        assert(not pcall(function() ts:SetTeleportGui("not_an_instance") end))

        -- SetTeleportSetting / GetTeleportSetting + 64-entry bound
        assert(ts:GetTeleportSetting("theme") == nil)
        ts:SetTeleportSetting("theme", "dark")
        ts:SetTeleportSetting("meta", { retries = 2, fast = true })
        assert(ts:GetTeleportSetting("theme") == "dark")
        local meta = ts:GetTeleportSetting("meta")
        assert(meta.retries == 2 and meta.fast == true)
        meta.retries = 99
        assert(ts:GetTeleportSetting("meta").retries == 2)
        ts:SetTeleportSetting("theme", nil)
        assert(ts:GetTeleportSetting("theme") == nil)

        for i = 1, 63 do
            ts:SetTeleportSetting("k_" .. tostring(i), i)
        end
        -- Total keys = 64 ("meta" + 63 "k_*" keys): updating existing succeeds, 65th fails
        ts:SetTeleportSetting("k_63", 630)
        assert(ts:GetTeleportSetting("k_63") == 630)
        assert(not pcall(function() ts:SetTeleportSetting("overflow_65", true) end))
        ts:SetTeleportSetting("k_1", nil)
        ts:SetTeleportSetting("overflow_65", true)
        assert(ts:GetTeleportSetting("overflow_65") == true)

        -- TeleportOptions creation, properties, and SetTeleportData / GetTeleportData
        local opts = Instance.new("TeleportOptions")
        assert(opts.ClassName == "TeleportOptions")
        assert(opts.ServerInstanceId == "")
        assert(opts.ReservedServerAccessCode == "")
        assert(opts.ShouldReserveServer == false)
        assert(opts:GetTeleportData() == nil)
        opts.ShouldReserveServer = true
        opts:SetTeleportData({ stage = 5, mode = "ranked" })
        local opts_data = opts:GetTeleportData()
        assert(opts_data.stage == 5 and opts_data.mode == "ranked")
        assert(not pcall(function() opts:SetTeleportData(function() end) end))

        -- 1. Teleport
        local loading_screen = Instance.new("ScreenGui", game)
        ts:Teleport(1818, lp, { from = "hub" }, loading_screen)
        assert(ts:GetLocalPlayerTeleportData().from == "hub")

        -- 2. TeleportToPlaceInstance
        ts:TeleportToPlaceInstance(2020, "job-abc-123", lp, "ArenaSpawn", { ticket = 7 }, loading_screen)
        assert(ts:GetLocalPlayerTeleportData().ticket == 7)

        -- 3. TeleportToPrivateServer
        ts:TeleportToPrivateServer(3030, "vip-code-xyz", { lp, buddy }, "VipPad", "vip_payload")
        assert(ts:GetLocalPlayerTeleportData() == "vip_payload")

        -- 4. TeleportAsync (with TeleportOptions reserving server)
        local async_res = ts:TeleportAsync(4040, { lp, buddy }, opts)
        assert(type(async_res.PrivateServerId) == "string" and #async_res.PrivateServerId == 36)
        assert(type(async_res.ReservedServerAccessCode) == "string" and #async_res.ReservedServerAccessCode == 36)
        assert(ts:GetLocalPlayerTeleportData().mode == "ranked")

        -- TeleportAsync without reservation returns empty server strings
        local plain_res = ts:TeleportAsync(4041)
        assert(plain_res.PrivateServerId == "" and plain_res.ReservedServerAccessCode == "")

        -- 5. TeleportPartyAsync returns jobId string
        local party_job = ts:TeleportPartyAsync(5050, { lp, buddy }, { squad = "alpha" })
        assert(type(party_job) == "string" and #party_job == 36)
        assert(ts:GetLocalPlayerTeleportData().squad == "alpha")

        -- Validation errors
        assert(not pcall(function() ts:Teleport(0) end))
        assert(not pcall(function() ts:Teleport(-10) end))
        assert(not pcall(function() ts:Teleport(1.5) end))
        assert(not pcall(function() ts:Teleport("1818") end))
        assert(not pcall(function() ts:Teleport(1818, foreign_player) end))
        assert(not pcall(function() ts:TeleportToPlaceInstance(1818, "") end))
        assert(not pcall(function() ts:TeleportToPrivateServer(1818, "code", "not_table") end))
        assert(not pcall(function() ts:TeleportAsync(1818, { foreign_player }) end))
        assert(not pcall(function() ts:TeleportAsync(1818, { lp }, loading_screen) end))
        assert(not pcall(function() ts:TeleportPartyAsync(1818, { loading_screen }) end))
    "#,
    )
    .exec()
    .unwrap();

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let fired: String = lua
        .load("return table.concat(on_teleport_log, '|')")
        .eval()
        .unwrap();
    assert_eq!(
        fired,
        "Started:1818:|Started:2020:ArenaSpawn|Started:3030:VipPad|Started:4040:|Started:4041:|Started:5050:"
    );

    {
        let guard = world.borrow();
        let reqs = guard.effects["teleport_requests"].as_array().unwrap();
        assert_eq!(reqs.len(), 6);
        assert_eq!(reqs[0]["kind"], "Teleport");
        assert_eq!(reqs[0]["place_id"], 1818);
        assert_eq!(reqs[1]["kind"], "TeleportToPlaceInstance");
        assert_eq!(reqs[1]["job_id"], "job-abc-123");
        assert_eq!(reqs[2]["kind"], "TeleportToPrivateServer");
        assert_eq!(reqs[3]["kind"], "TeleportAsync");
        assert_eq!(reqs[3]["should_reserve_server"], true);
        assert_eq!(reqs[5]["kind"], "TeleportPartyAsync");
        assert!(reqs[5]["job_id"].as_str().is_some_and(|s| s.len() == 36));
    }

    // Verify world.effects["teleport_requests"] caps cleanly at 64 entries
    lua.load(
        r#"
        local ts = game:GetService("TeleportService")
        for i = 1, 75 do
            ts:Teleport(10000 + i)
        end
    "#,
    )
    .exec()
    .unwrap();
    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let guard = world.borrow();
    let reqs = guard.effects["teleport_requests"].as_array().unwrap();
    assert_eq!(reqs.len(), 64);
    assert_eq!(reqs[0]["place_id"], 10012);
    assert_eq!(reqs[63]["place_id"], 10075);
}

#[test]
fn player_and_players_expose_ping_social_group_appearance_and_fallback_properties() {
    let snapshot = json!({
        "version": 1,
        "sequence": 1,
        "local_player": "plr",
        "services": { "Players": "players", "Stats": "stats", "Workspace": "ws" },
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "parent": null, "properties": {}, "server_owned": true},
            {"id": "ws", "class_name": "Workspace", "name": "Workspace", "parent": "game", "properties": {}, "server_owned": true},
            {"id": "players", "class_name": "Players", "name": "Players", "parent": "game", "properties": {}, "server_owned": true},
            {"id": "stats", "class_name": "Stats", "name": "Stats", "parent": "game", "properties": {}, "server_owned": true},
            {"id": "char", "class_name": "Model", "name": "TesterChar", "parent": "ws", "properties": {}, "server_owned": true},
            {"id": "hrp", "class_name": "Part", "name": "HumanoidRootPart", "parent": "char", "properties": {}, "server_owned": true},
            {"id": "hum", "class_name": "Humanoid", "name": "Humanoid", "parent": "char", "properties": {}, "server_owned": true},
            {"id": "acc", "class_name": "Accessory", "name": "CoolHair", "parent": "char", "properties": {}, "server_owned": true},
            {"id": "shirt", "class_name": "Shirt", "name": "TopShirt", "parent": "char", "properties": {}, "server_owned": true},
            {"id": "pants", "class_name": "Pants", "name": "Jeans", "parent": "char", "properties": {}, "server_owned": true},
            {"id": "tshirt", "class_name": "ShirtGraphic", "name": "LogoTee", "parent": "char", "properties": {}, "server_owned": true},
            {"id": "colors", "class_name": "BodyColors", "name": "Body Colors", "parent": "char", "properties": {}, "server_owned": true},
            {"id": "cmesh", "class_name": "CharacterMesh", "name": "TorsoMesh", "parent": "char", "properties": {}, "server_owned": true},
            {"id": "tool", "class_name": "Tool", "name": "Sword", "parent": "char", "properties": {}, "server_owned": true},
            {"id": "plr", "class_name": "Player", "name": "Tester", "parent": "players", "properties": {"UserId": 42, "Character": {"$ref": "char"}}, "server_owned": true},
            {"id": "plr_no_char", "class_name": "Player", "name": "Spectator", "parent": "players", "properties": {"UserId": 77}, "server_owned": true}
        ]
    });
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    crate::rust_host::install_bindings(&lua, &world).unwrap();

    lua.load(
        r#"
        local players = game:GetService("Players")
        local plr = players.LocalPlayer
        local spec = players:FindFirstChild("Spectator")

        -- Default ping when Stats RTT is absent -> 0.045s
        -- (single precision, as Roblox's float field)
        assert(plr:GetNetworkPing() == buffer.readf32((function() local b = buffer.create(4) buffer.writef32(b, 0, 0.045) return b end)(), 0))
        assert(not pcall(function() plr:GetNetworkPing(1) end))

        -- Social & Group defaults + validation
        assert(plr:IsFriendsWith(42) == false)
        assert(plr:IsFriendsWith(77) == false)
        assert(plr:IsFriendsWith(999999) == false)
        assert(not pcall(function() plr:IsFriendsWith() end))
        assert(not pcall(function() plr:IsFriendsWith("77") end))
        assert(not pcall(function() plr:IsFriendsWith(1.5) end))

        assert(plr:IsInGroup(1200769) == false)
        assert(plr:GetRankInGroup(1200769) == 0)
        assert(plr:GetRoleInGroup(1200769) == "Guest")
        assert(not pcall(function() plr:IsInGroup("bad") end))
        assert(not pcall(function() plr:GetRankInGroup(0/0) end))
        assert(not pcall(function() plr:GetRoleInGroup() end))

        -- Appearance helpers
        assert(plr:HasAppearanceLoaded() == true)
        assert(spec:HasAppearanceLoaded() == true)
        assert(not pcall(function() plr:HasAppearanceLoaded(true) end))

        -- ClearCharacterAppearance removes appearance items while keeping rig & tools
        spec:ClearCharacterAppearance() -- safe no-op without Character
        local char = plr.Character
        assert(char:FindFirstChild("CoolHair") ~= nil)
        assert(char:FindFirstChild("TopShirt") ~= nil)
        plr:ClearCharacterAppearance()
        assert(char:FindFirstChild("CoolHair") == nil)
        assert(char:FindFirstChild("TopShirt") == nil)
        assert(char:FindFirstChild("Jeans") == nil)
        assert(char:FindFirstChild("LogoTee") == nil)
        assert(char:FindFirstChild("Body Colors") == nil)
        assert(char:FindFirstChild("TorsoMesh") == nil)
        assert(char:FindFirstChild("HumanoidRootPart") ~= nil)
        assert(char:FindFirstChild("Humanoid") ~= nil)
        assert(char:FindFirstChild("Sword") ~= nil)

        -- Players fallback properties & mutability rules
        assert(players.RespawnTime == 5.0)
        assert(players.MaxPlayers == 50)
        assert(players.PreferredPlayers == 50)
        assert(players.CharacterAutoLoads == true)

        players.RespawnTime = 2.5
        players.CharacterAutoLoads = false
        assert(players.RespawnTime == 2.5)
        assert(players.CharacterAutoLoads == false)
        assert(not pcall(function() players.MaxPlayers = 100 end))
        assert(not pcall(function() players.PreferredPlayers = 20 end))
        assert(not pcall(function() players.RespawnTime = -1 end))
        -- Roblox (checked with oc-luau): bool properties take any value by truthiness.
        players.CharacterAutoLoads = "no"
        assert(players.CharacterAutoLoads == true)
    "#,
    )
    .exec()
    .unwrap();

    // Measured RTT in session_stats converts ms -> seconds
    world.borrow_mut().snapshot["session_stats"] = json!({"network_rtt_ms": 32.5});
    let measured_ping: f64 = lua
        .load("return game:GetService('Players').LocalPlayer:GetNetworkPing()")
        .eval()
        .unwrap();
    assert_eq!(measured_ping, 0.0325f32 as f64);

    // Explicit snapshot properties on Players take precedence over fallback defaults
    let custom_snapshot = json!({
        "version": 1,
        "sequence": 1,
        "services": { "Players": "players" },
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "parent": null, "properties": {}},
            {"id": "players", "class_name": "Players", "name": "Players", "parent": "game", "properties": {
                "RespawnTime": 8.0,
                "MaxPlayers": 16,
                "PreferredPlayers": 12,
                "CharacterAutoLoads": false
            }}
        ]
    });
    let custom_world = Rc::new(RefCell::new(
        World::from_snapshot(&custom_snapshot, None).unwrap(),
    ));
    let lua2 = Lua::new();
    world::install(&lua2, &custom_world).unwrap();
    signals::install(&lua2, &custom_world).unwrap();
    services::install(&lua2, &custom_world).unwrap();
    lua2.load(
        r#"
        local p = game:GetService("Players")
        assert(p.RespawnTime == 8.0)
        assert(p.MaxPlayers == 16)
        assert(p.PreferredPlayers == 12)
        assert(p.CharacterAutoLoads == false)
    "#,
    )
    .exec()
    .unwrap();
}

#[test]
fn workspace_exposes_monotonic_server_time_physics_fps_awake_parts_uptime_and_destroy_height() {
    use super::scheduler;
    use std::time::{Duration, Instant};

    let snapshot = json!({
        "version": 1,
        "sequence": 1,
        "services": { "Workspace": "ws" },
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "parent": null, "properties": {}, "server_owned": true},
            {"id": "ws", "class_name": "Workspace", "name": "Workspace", "parent": "game", "properties": {}, "server_owned": true},
            {"id": "terrain", "class_name": "Terrain", "name": "Terrain", "parent": "ws", "properties": {"Anchored": true}, "server_owned": true},
            {"id": "floor", "class_name": "Part", "name": "Baseplate", "parent": "ws", "properties": {"Anchored": true}, "server_owned": true},
            {"id": "crate1", "class_name": "Part", "name": "Crate1", "parent": "ws", "properties": {"Anchored": false}, "server_owned": true},
            {"id": "folder", "class_name": "Folder", "name": "DebrisFolder", "parent": "ws", "properties": {}, "server_owned": true},
            {"id": "wedge1", "class_name": "WedgePart", "name": "LooseWedge", "parent": "folder", "properties": {"Anchored": false}, "server_owned": true},
            {"id": "outside", "class_name": "Part", "name": "DetachedPart", "parent": "game", "properties": {"Anchored": false}, "server_owned": true}
        ]
    });
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    crate::rust_host::install_bindings(&lua, &world).unwrap();

    let (t1, dgt1): (f64, f64) = lua
        .load(
            r#"
            assert(workspace:GetRealPhysicsFPS() == 60.0)
            setfpscap(144)
            assert(workspace:GetRealPhysicsFPS() == 144.0)
            setfpscap(0)
            assert(workspace:GetRealPhysicsFPS() == 60.0)
            setfpscap(60)
            assert(not pcall(function() workspace:GetRealPhysicsFPS(1) end))

            -- Awake parts = crate1 + wedge1 (2 unanchored BaseParts inside Workspace)
            assert(workspace:GetNumAwakeParts() == 2)
            local dyn_part = Instance.new("Part", workspace)
            assert(workspace:GetNumAwakeParts() == 3)
            dyn_part.Anchored = true
            assert(workspace:GetNumAwakeParts() == 2)
            dyn_part.Anchored = false
            assert(workspace:GetNumAwakeParts() == 3)
            dyn_part:Destroy()
            assert(workspace:GetNumAwakeParts() == 2)
            assert(not pcall(function() workspace:GetNumAwakeParts(true) end))

            -- FallenPartsDestroyHeight default -500 and writable with Changed signal
            ws_changed = {}
            workspace.Changed:Connect(function(prop) table.insert(ws_changed, prop) end)
            assert(workspace.FallenPartsDestroyHeight == -500.0)
            workspace.FallenPartsDestroyHeight = -1250.5
            assert(workspace.FallenPartsDestroyHeight == -1250.5)
            assert(not pcall(function() workspace.FallenPartsDestroyHeight = 0/0 end))
            assert(not pcall(function() workspace.FallenPartsDestroyHeight = math.huge end))
            -- Roblox (checked with oc-luau): a non-numeric string writes 0 with a warning,
            -- so no failing write is checked here.

            local s1 = workspace:GetServerTimeNow()
            local s2 = workspace:GetServerTimeNow()
            assert(s1 > 1700000000.0 and s2 >= s1)
            assert(not pcall(function() workspace:GetServerTimeNow(1) end))
            local g1 = workspace.DistributedGameTime
            assert(type(g1) == "number" and g1 >= 0.0)
            return s2, g1
        "#,
        )
        .eval()
        .unwrap();

    std::thread::sleep(Duration::from_millis(12));

    let (t3, dgt2): (f64, f64) = lua
        .load("return workspace:GetServerTimeNow(), workspace.DistributedGameTime")
        .eval()
        .unwrap();
    assert!(t3 > t1, "GetServerTimeNow must advance monotonically: {t3} <= {t1}");
    assert!(
        dgt2 > dgt1,
        "DistributedGameTime must advance with VM uptime: {dgt2} <= {dgt1}"
    );

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(50));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let changed: String = lua
        .load("return table.concat(ws_changed, ',')")
        .eval()
        .unwrap();
    assert_eq!(changed, "FallenPartsDestroyHeight");
}

#[test]
fn marketplace_service_auto_provisions_ownership_overrides_product_info_pages_and_prompts() {
    use super::scheduler;
    use std::time::{Duration, Instant};

    let snapshot = json!({
        "version": 1,
        "sequence": 1,
        "local_player": "plr",
        "services": { "Players": "players" },
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "parent": null, "properties": {}, "server_owned": true},
            {"id": "players", "class_name": "Players", "name": "Players", "parent": "game", "properties": {}, "server_owned": true},
            {"id": "plr", "class_name": "Player", "name": "Buyer", "parent": "players", "properties": {"UserId": 4242}, "server_owned": true}
        ]
    });
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    crate::rust_host::install_bindings(&lua, &world).unwrap();

    let other_world = fixture();
    let foreign_player = world::instance(&lua, &other_world, "player").unwrap();
    lua.globals().set("foreign_player", foreign_player).unwrap();

    // Per-VM internal state overrides (user-specific and wildcard)
    services::set_marketplace_gamepass_override(&lua, &world, Some(4242), 777, Some(true)).unwrap();
    services::set_marketplace_gamepass_override(&lua, &world, None, 888, Some(true)).unwrap();

    lua.load(
        r#"
        local mps = game:GetService("MarketplaceService")
        assert(mps ~= nil and mps.ClassName == "MarketplaceService" and mps.Parent == game)
        assert(game.MarketplaceService == mps and game:FindService("MarketplaceService") == mps)

        local plr = game:GetService("Players").LocalPlayer

        -- GamePass ownership: false default, internal VM overrides, and attribute overrides
        assert(mps:UserOwnsGamePassAsync(4242, 100) == false)
        assert(mps:UserOwnsGamePassAsync(4242, 777) == true)
        assert(mps:UserOwnsGamePassAsync(9999, 777) == false)
        assert(mps:UserOwnsGamePassAsync(9999, 888) == true)

        mps:SetAttribute("GamePass_4242_555", true)
        mps:SetAttribute("GamePass_666", true)
        assert(mps:UserOwnsGamePassAsync(4242, 555) == true)
        assert(mps:UserOwnsGamePassAsync(1111, 555) == false)
        assert(mps:UserOwnsGamePassAsync(1111, 666) == true)

        -- PlayerOwnsAsset & PlayerOwnsBundle
        assert(mps:PlayerOwnsAsset(plr, 12345) == false)
        assert(mps:PlayerOwnsAssetAsync(plr, 12345) == false)
        assert(mps:PlayerOwnsBundle(plr, 54321) == false)
        assert(mps:PlayerOwnsBundleAsync(plr, 54321) == false)
        mps:SetAttribute("Asset_12345", true)
        mps:SetAttribute("Bundle_4242_54321", true)
        assert(mps:PlayerOwnsAsset(plr, 12345) == true)
        assert(mps:PlayerOwnsBundle(plr, 54321) == true)

        -- GetProductInfo with default and explicit Enum.InfoType
        local info = mps:GetProductInfo(1818)
        assert(info.AssetId == 1818 and info.ProductId == 1818)
        assert(info.Name == "Asset_1818" and info.Description == "")
        assert(info.AssetTypeId == 0)
        assert(info.IsForSale == false and info.IsPublicDomain == false)
        assert(info.IsLimited == false and info.IsLimitedUnique == false)
        assert(info.PriceInRobux == 0 and info.IconImageAssetId == 0)
        assert(type(info.Creator) == "table")
        assert(info.Creator.Id == 1 and info.Creator.Name == "Roblox")
        assert(info.Creator.CreatorType == "User" and info.Creator.HasVerifiedBadge == true)

        local gp_info = mps:GetProductInfo(909, Enum.InfoType.GamePass)
        assert(gp_info.AssetId == 909 and gp_info.Name == "Asset_909")
        local zero_info = mps:GetProductInfo(0)
        assert(zero_info.AssetId == 0 and zero_info.Name == "Asset_0")

        -- GetDeveloperProductsAsync returns Pages-like object
        local pages = mps:GetDeveloperProductsAsync()
        assert(pages.IsFinished == true)
        assert(pages:IsA("Pages") and pages:IsA("StandardPages") and pages:IsA("Instance"))
        local page = pages:GetCurrentPage()
        assert(type(page) == "table" and #page == 0)
        page[1] = "mutated"
        assert(#pages:GetCurrentPage() == 0)
        pages:AdvanceToNextPageAsync()
        assert(pages.IsFinished == true)
        assert(not pcall(function() pages.IsFinished = false end))

        -- Prompt signals are read-only and fire with wasPurchased = false
        assert(not pcall(function() mps.PromptPurchaseFinished = true end))
        assert(not pcall(function() mps.PromptGamePassPurchaseFinished = true end))
        assert(not pcall(function() mps.PromptProductPurchaseFinished = true end))
        assert(not pcall(function() mps.PromptBundlePurchaseFinished = true end))
        assert(not pcall(function() mps.PromptPremiumPurchaseFinished = true end))

        prompt_events = {}
        mps.PromptPurchaseFinished:Connect(function(p, id, bought)
            table.insert(prompt_events, "asset:" .. p.Name .. ":" .. tostring(id) .. ":" .. tostring(bought))
        end)
        mps.PromptGamePassPurchaseFinished:Connect(function(p, id, bought)
            table.insert(prompt_events, "pass:" .. p.Name .. ":" .. tostring(id) .. ":" .. tostring(bought))
        end)
        mps.PromptProductPurchaseFinished:Connect(function(uid, id, bought)
            table.insert(prompt_events, "prod:" .. tostring(uid) .. ":" .. tostring(id) .. ":" .. tostring(bought))
        end)
        mps.PromptBundlePurchaseFinished:Connect(function(p, id, bought)
            table.insert(prompt_events, "bundle:" .. p.Name .. ":" .. tostring(id) .. ":" .. tostring(bought))
        end)
        mps.PromptPremiumPurchaseFinished:Connect(function()
            table.insert(prompt_events, "premium:closed")
        end)

        mps:PromptPurchase(plr, 101, false, Enum.CurrencyType.Robux)
        mps:PromptGamePassPurchase(plr, 202)
        mps:PromptProductPurchase(plr, 303, true, Enum.CurrencyType.Default)
        mps:PromptBundlePurchase(plr, 404)
        mps:PromptPremiumPurchase(plr)

        -- Argument validation
        assert(not pcall(function() mps:UserOwnsGamePassAsync("4242", 1) end))
        assert(not pcall(function() mps:UserOwnsGamePassAsync(4242, -1) end))
        assert(not pcall(function() mps:PlayerOwnsAsset(foreign_player, 1) end))
        assert(not pcall(function() mps:PlayerOwnsBundle(game, 1) end))
        assert(not pcall(function() mps:GetProductInfo(-5) end))
        assert(not pcall(function() mps:GetProductInfo(10, Enum.Material.Plastic) end))
        assert(not pcall(function() mps:GetDeveloperProductsAsync(1) end))
        assert(not pcall(function() mps:PromptPurchase(foreign_player, 101) end))
        assert(not pcall(function() mps:PromptPurchase(plr, 101, "not_bool") end))
        assert(not pcall(function() mps:PromptPurchase(plr, 101, true, Enum.InfoType.Asset) end))
        assert(not pcall(function() mps:PromptPremiumPurchase() end))
    "#,
    )
    .exec()
    .unwrap();

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let log: String = lua
        .load("return table.concat(prompt_events, '|')")
        .eval()
        .unwrap();
    assert_eq!(
        log,
        "asset:Buyer:101:false|pass:Buyer:202:false|prod:4242:303:false|bundle:Buyer:404:false|premium:closed"
    );
}

#[test]
fn badge_and_group_services_auto_provision_and_return_structured_defaults() {
    let (lua, _world) = setup();
    lua.load(
        r#"
        local bs = game:GetService("BadgeService")
        local gs = game:GetService("GroupService")
        assert(bs == game.BadgeService and game:FindService("BadgeService") == bs)
        assert(gs == game.GroupService and game:FindService("GroupService") == gs)

        assert(bs:UserHasBadgeAsync(42, 2124) == false)
        assert(bs:UserHasBadge(42, 2124) == false)
        bs:SetAttribute("Badge_42_2124", true)
        assert(bs:UserHasBadgeAsync(42, 2124) == true)
        assert(bs:UserHasBadgeAsync(99, 2124) == false)

        local binfo = bs:GetBadgeInfoAsync(2124)
        assert(binfo.Name == "Badge_2124")
        assert(binfo.Description == "")
        assert(binfo.IconImageId == 0)
        assert(binfo.IsEnabled == true)

        local groups = gs:GetGroupsAsync(42)
        assert(type(groups) == "table" and #groups == 0)

        local ginfo = gs:GetGroupInfoAsync(1200769)
        assert(ginfo.Id == 1200769)
        assert(ginfo.Name == "Group_1200769")
        assert(type(ginfo.Owner) == "table" and ginfo.Owner.Id == 1 and ginfo.Owner.Name == "Owner")
        assert(ginfo.EmblemUrl == "" and ginfo.Description == "")
        assert(type(ginfo.Roles) == "table" and #ginfo.Roles == 0)

        assert(not pcall(function() bs:UserHasBadgeAsync(42, -1) end))
        assert(not pcall(function() bs:GetBadgeInfoAsync("bad") end))
        assert(not pcall(function() gs:GetGroupsAsync("bad") end))
        assert(not pcall(function() gs:GetGroupInfoAsync(-5) end))
    "#,
    )
    .exec()
    .unwrap();
}

#[test]
fn lighting_syncs_clock_time_time_of_day_minutes_and_computes_unit_solar_lunar_vectors() {
    use super::scheduler;
    use std::time::{Duration, Instant};

    let (lua, world) = setup();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    super::numeric::install(&lua).unwrap();

    lua.load(
        r#"
        local lighting = game:GetService("Lighting")
        assert(lighting == game.Lighting and game:FindService("Lighting") == lighting)

        -- Defaults: 14:00:00 / ClockTime 14 / 840 minutes / lat 41.733 / moon phase 0.75
        assert(lighting.ClockTime == 14.0)
        assert(lighting.TimeOfDay == "14:00:00")
        assert(lighting:GetMinutesAfterMidnight() == 840.0)
        assert(lighting:getMinutesAfterMidnight() == 840.0)
        assert(math.abs(lighting.GeographicLatitude - 41.733) < 1e-6)
        assert(lighting:GetMoonPhase() == 0.75)

        lighting_props = {}
        lighting_events = 0
        lighting.Changed:Connect(function(prop)
            table.insert(lighting_props, prop)
        end)
        lighting.LightingChanged:Connect(function(skyChanged)
            assert(skyChanged == false)
            lighting_events += 1
        end)

        -- Writing ClockTime syncs TimeOfDay and GetMinutesAfterMidnight
        lighting.ClockTime = 6.5
        assert(lighting.ClockTime == 6.5)
        assert(lighting.TimeOfDay == "06:30:00")
        assert(lighting:GetMinutesAfterMidnight() == 390.0)

        -- Writing TimeOfDay syncs ClockTime and GetMinutesAfterMidnight
        lighting.TimeOfDay = "18:30:00"
        assert(lighting.ClockTime == 18.5)
        assert(lighting.TimeOfDay == "18:30:00")
        assert(lighting:GetMinutesAfterMidnight() == 1110.0)

        -- SetMinutesAfterMidnight wraps negative and >1440 values via rem_euclid(1440)
        lighting:SetMinutesAfterMidnight(-90)
        assert(lighting:GetMinutesAfterMidnight() == 1350.0)
        assert(lighting.ClockTime == 22.5)
        assert(lighting.TimeOfDay == "22:30:00")

        lighting:SetMinutesAfterMidnight(1500)
        assert(lighting:GetMinutesAfterMidnight() == 60.0)
        assert(lighting.ClockTime == 1.0)
        assert(lighting.TimeOfDay == "01:00:00")

        -- Solar and lunar direction unit vectors across times of day and latitudes
        lighting.GeographicLatitude = 0.0
        lighting.ClockTime = 12.0
        local noon_eq = lighting:GetSunDirection()
        local noon_moon = lighting:GetMoonDirection()
        assert(math.abs(noon_eq.Magnitude - 1.0) < 1e-5)
        assert(math.abs(noon_moon.Magnitude - 1.0) < 1e-5)
        assert((noon_eq + noon_moon).Magnitude < 1e-5)
        assert(noon_eq.Y > 0.999 and math.abs(noon_eq.X) < 1e-5 and math.abs(noon_eq.Z) < 1e-5)

        lighting.GeographicLatitude = 45.0
        local noon_tilted = lighting:GetSunDirection()
        assert(math.abs(noon_tilted.Magnitude - 1.0) < 1e-5)
        assert(math.abs(noon_tilted.Y - math.sqrt(0.5)) < 1e-4)
        assert(math.abs(noon_tilted.Z + math.sqrt(0.5)) < 1e-4)

        lighting.ClockTime = 6.0
        local sunrise = lighting:GetSunDirection()
        assert(math.abs(sunrise.Magnitude - 1.0) < 1e-5)
        assert(math.abs(sunrise.Y) < 1e-5)

        lighting.ClockTime = 0.0
        local midnight_sun = lighting:GetSunDirection()
        local midnight_moon = lighting:GetMoonDirection()
        assert(midnight_sun.Y < -0.5 and midnight_moon.Y > 0.5)

        -- Validation
        assert(not pcall(function() lighting.ClockTime = 0/0 end))
        assert(not pcall(function() lighting.ClockTime = math.huge end))
        assert(not pcall(function() lighting.TimeOfDay = "not_a_time" end))
        assert(not pcall(function() lighting.TimeOfDay = "25:00:00" end))
        assert(not pcall(function() lighting.TimeOfDay = "12:60:00" end))
        assert(not pcall(function() lighting.GeographicLatitude = 0/0 end))
        assert(not pcall(function() lighting:SetMinutesAfterMidnight(math.huge) end))
        assert(not pcall(function() lighting.LightingChanged = false end))
    "#,
    )
    .exec()
    .unwrap();

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let events: i64 = lua.load("return lighting_events").eval().unwrap();
    assert!(events >= 5, "expected LightingChanged to fire on time/latitude updates, got {events}");

    // Ensure no bogus replication mutations were emitted for Lighting local property sync
    let lighting_id = world.borrow().services["Lighting"].clone();
    let set_mutations_for_lighting = world
        .borrow()
        .effects
        .get("mutations")
        .and_then(|m| m.as_array())
        .map_or(0, |arr| {
            arr.iter()
                .filter(|row| row["kind"] == "set" && row["id"] == lighting_id)
                .count()
        });
    assert_eq!(set_mutations_for_lighting, 0);
}

#[test]
fn chat_social_avatar_editor_and_physics_services_work_without_geometry_collisions() {
    use super::scheduler;
    use std::time::{Duration, Instant};

    let snapshot = json!({
        "version": 1,
        "sequence": 1,
        "local_player": "plr",
        "services": { "Players": "players", "Workspace": "ws" },
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "parent": null, "properties": {}, "server_owned": true},
            {"id": "ws", "class_name": "Workspace", "name": "Workspace", "parent": "game", "properties": {}, "server_owned": true},
            {"id": "players", "class_name": "Players", "name": "Players", "parent": "game", "properties": {}, "server_owned": true},
            {"id": "plr", "class_name": "Player", "name": "Chatter", "parent": "players", "properties": {"UserId": 101}, "server_owned": true},
            {"id": "plr2", "class_name": "Player", "name": "Listener", "parent": "players", "properties": {"UserId": 202}, "server_owned": true}
        ]
    });
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    crate::rust_host::install_bindings(&lua, &world).unwrap();

    lua.load(
        r#"
        local chat = game:GetService("Chat")
        local social = game:GetService("SocialService")
        local aes = game:GetService("AvatarEditorService")
        local phys = game:GetService("PhysicsService")
        local players = game:GetService("Players")
        local p1 = players.LocalPlayer
        local p2 = players:FindFirstChild("Listener")

        assert(chat == game.Chat and social == game.SocialService)
        assert(aes == game.AvatarEditorService and phys == game.PhysicsService)

        -- 1. Chat service + Chatted signal (while preserving Player.Chatted)
        assert(typeof(p1.Chatted) == "RBXScriptSignal")
        assert(chat:FilterStringAsync("hello world", p1, p2) == "hello world")
        assert(chat:FilterStringAsync("with nil", nil, nil) == "with nil")
        assert(chat:FilterStringForBroadcast("shoutout", p1) == "shoutout")
        assert(chat:CanUserChatAsync(101) == true)
        assert(chat:CanUsersChatAsync(101, 202) == true)

        chat_log = {}
        chat.Chatted:Connect(function(part, msg, color)
            table.insert(chat_log, part.Name .. ":" .. msg .. ":" .. color.Name)
        end)
        local head = Instance.new("Part", workspace)
        head.Name = "Head"
        chat:Chat(head, "Hi there!")
        chat:Chat(head, "Alert!", Enum.ChatColor.Red)
        assert(not pcall(function() chat.Chatted = nil end))
        assert(not pcall(function() chat:Chat(players, "bad target") end))

        -- 2. SocialService
        assert(social:CanSendGameInviteAsync(p1) == false)
        assert(social:CanSendGameInviteAsync(p1, 202) == false)
        invite_closed = {}
        social.GameInvitePromptClosed:Connect(function(plr, recipients)
            table.insert(invite_closed, plr.Name .. ":" .. tostring(#recipients))
        end)
        social:PromptGameInvite(p1)
        local invite_opts = Instance.new("ExperienceInviteOptions")
        social:PromptGameInvite(p1, invite_opts)
        assert(not pcall(function() social:PromptGameInvite(p1, head) end))
        assert(not pcall(function() social.GameInvitePromptClosed = false end))

        -- 3. AvatarEditorService
        local params = CatalogSearchParams.new()
        params.SearchKeyword = "fedora"
        local cat_pages = aes:SearchCatalog(params)
        assert(cat_pages.IsFinished == true and cat_pages:IsA("CatalogPages") and cat_pages:IsA("Pages"))
        assert(#cat_pages:GetCurrentPage() == 0)
        cat_pages:AdvanceToNextPageAsync()
        assert(#aes:SearchCatalog():GetCurrentPage() == 0)
        assert(#aes:SearchCatalogAsync({}):GetCurrentPage() == 0)
        assert(not pcall(function() aes:SearchCatalog(123) end))

        -- 4. PhysicsService (coexisting cleanly with geometry.rs registrations!)
        assert(phys:GetMaxCollisionGroups() == 32)
        assert(phys:IsCollisionGroupRegistered("Default") == true)
        assert(phys:IsCollisionGroupRegistered("Ghosts") == false)

        phys:RegisterCollisionGroup("Ghosts")
        assert(phys:IsCollisionGroupRegistered("Ghosts") == true)
        assert(phys:CollisionGroupsAreCollidable("Default", "Ghosts") == true)
        phys:CollisionGroupSetCollidable("Default", "Ghosts", false)
        assert(phys:CollisionGroupsAreCollidable("Default", "Ghosts") == false)

        local reg = phys:GetRegisteredCollisionGroups()
        assert(#reg == 2 and reg[1].name == "Default" and reg[2].name == "Ghosts")

        -- Verify geometry.rs methods (GetCollisionGroupId, BasePart:CanCollideWith) see the synced matrix!
        assert(phys:GetCollisionGroupId("Ghosts") == 1)
        local a = Instance.new("Part", workspace)
        local b = Instance.new("Part", workspace)
        a.CanCollide = true
        b.CanCollide = true
        b.CollisionGroup = "Ghosts"
        assert(a:CanCollideWith(b) == false)

        phys:RenameCollisionGroup("Ghosts", "Specters")
        assert(phys:IsCollisionGroupRegistered("Ghosts") == false)
        assert(phys:IsCollisionGroupRegistered("Specters") == true)
        assert(phys:CollisionGroupsAreCollidable("Default", "Specters") == false)

        phys:UnregisterCollisionGroup("Specters")
        assert(phys:IsCollisionGroupRegistered("Specters") == false)
        assert(#phys:GetRegisteredCollisionGroups() == 1)

        assert(not pcall(function() phys:UnregisterCollisionGroup("Default") end))
        assert(not pcall(function() phys:RenameCollisionGroup("Default", "Custom") end))
    "#,
    )
    .exec()
    .unwrap();

    let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let (chatted, invites): (String, String) = lua
        .load("return table.concat(chat_log, '|'), table.concat(invite_closed, '|')")
        .eval()
        .unwrap();
    assert_eq!(chatted, "Head:Hi there!:White|Head:Alert!:Red");
    assert_eq!(invites, "Chatter:0|Chatter:0");
}

#[test]
fn datamodel_bind_to_close_enforces_64_callback_bound_and_get_jobs_info_reports_scheduler_jobs() {
    let snapshot = json!({
        "version": 1,
        "sequence": 1,
        "services": { "Workspace": "ws" },
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "parent": null, "properties": {}, "server_owned": true},
            {"id": "ws", "class_name": "Workspace", "name": "Workspace", "parent": "game", "properties": {}, "server_owned": true}
        ]
    });
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    crate::rust_host::install_bindings(&lua, &world).unwrap();

    lua.load(
        r#"
        close_order = {}
        game:BindToClose(function() table.insert(close_order, "first") end)
        game:BindToClose(function() table.insert(close_order, "second") end)
        for i = 3, 64 do
            local idx = i
            game:BindToClose(function() table.insert(close_order, tostring(idx)) end)
        end
        -- 65th callback exceeds bounded 64-slot storage
        assert(not pcall(function() game:BindToClose(function() end) end))
        assert(not pcall(function() game:BindToClose("not_a_fn") end))
        assert(not pcall(function() game:BindToClose() end))

        -- GetJobsInfo returns array of {Name, DutyCycle, StepsPerSecond, StepTime}
        setfpscap(120)
        local jobs = game:GetJobsInfo()
        assert(type(jobs) == "table" and #jobs >= 1)
        local found_heartbeat = false
        for _, job in ipairs(jobs) do
            assert(type(job.Name) == "string" and #job.Name > 0)
            assert(type(job.DutyCycle) == "number" and job.DutyCycle >= 0)
            assert(job.StepsPerSecond == 120.0)
            assert(type(job.StepTime) == "number" and job.StepTime >= 0)
            if job.Name == "Heartbeat" then
                found_heartbeat = true
            end
        end
        assert(found_heartbeat)
        assert(not pcall(function() game:GetJobsInfo(true) end))
    "#,
    )
    .exec()
    .unwrap();

    let executed = services::run_close_callbacks(&lua, &world).unwrap();
    assert_eq!(executed, 64);
    let summary: (usize, String, String, String) = lua
        .load("return #close_order, close_order[1], close_order[2], close_order[64]")
        .eval()
        .unwrap();
    assert_eq!(
        summary,
        (64, "first".into(), "second".into(), "64".into())
    );
}

#[test]
fn log_service_delivers_messages_once_the_queue_runs_dry() {
    // Roblox (checked): MessageOut and GetLogHistory get a message only once
    // the scheduler's queue has run dry, so a connection made later in the
    // same cycle still receives it; a message logged by a MessageOut handler
    // itself is dropped, one it defers is delivered.
    use super::scheduler;
    use std::time::{Duration, Instant};
    let world = fixture();
    let lua = Lua::new();
    let sched = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    crate::rust_host::install_bindings(&lua, &world).unwrap();
    let body = lua
        .load(
            r#"
            local log = game:GetService("LogService")
            local function inhist(m) for _, h in log:GetLogHistory() do if h.message == m then return true end end return false end
            got = {}
            print("@a")
            immediate = inhist("@a")
            task.defer(function() table.insert(got, "D1") end)
            log.MessageOut:Connect(function(m)
                if m:sub(1, 1) ~= "@" then return end
                table.insert(got, m)
                if m == "@a" then
                    print("@inner")
                    task.defer(function() print("@deferred") end)
                end
            end)
            table.insert(got, "connected")
        "#,
        )
        .into_function()
        .unwrap();
    scheduler::enqueue(&lua, body, mlua::MultiValue::new()).unwrap();
    for _ in 0..3 {
        let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(100));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
    let (got, immediate, inner): (String, bool, bool) = lua
        .load(r#"
            local log = game:GetService("LogService")
            local inner = false
            for _, h in log:GetLogHistory() do if h.message == "@inner" then inner = true end end
            return table.concat(got, " | "), immediate, inner
        "#)
        .eval()
        .unwrap();
    assert_eq!(got, "connected | D1 | @a | @deferred");
    assert!(!immediate);
    assert!(!inner);
}

#[test]
fn get_tagged_index_matches_a_full_scan_through_random_edits() {
    // GetTagged answers from a maintained tag index; after every edit it must hold
    // exactly the tagged instances a pass over the whole DataModel finds.
    let (lua,_ctx,_sched)=collection_runtime();
    lua.load(r#"
        local seed = 12345
        local function rand(n) seed = (seed * 1103515245 + 12345) % 2147483648; return seed % n + 1 end
        local tags = {'a', 'b', 'c'}
        local pool = {}
        local holders = {game, Instance.new('Folder', game)}
        for i = 1, 30 do
            local item = Instance.new(i % 3 == 0 and 'Folder' or 'Part')
            item.Parent = holders[rand(#holders)]
            table.insert(pool, item)
            if item:IsA('Folder') then table.insert(holders, item) end
        end
        local function scan(tag)
            local found = {}
            for _, item in ipairs(game:GetDescendants()) do
                -- Fixture instances whose tags never arrived raise; GetTagged skips them.
                local ok, has = pcall(item.HasTag, item, tag)
                if ok and has then found[item] = true end
            end
            return found
        end
        for round = 1, 600 do
            local item = pool[rand(#pool)]
            local op = rand(7)
            -- Edits of destroyed instances fail; that is fine here.
            pcall(function()
            if op <= 2 then
                item:AddTag(tags[rand(3)])
            elseif op == 3 then
                item:RemoveTag(tags[rand(3)])
            elseif op == 4 then
                local target = holders[rand(#holders)]
                if target ~= item and not target:IsDescendantOf(item) then item.Parent = target end
            elseif op == 5 then
                item.Parent = nil
            elseif op == 6 and rand(10) == 1 then
                item:Destroy()
                local fresh = Instance.new('Part', holders[rand(#holders)])
                fresh:AddTag(tags[rand(3)])
                table.insert(pool, fresh)
            else
                item.Name = 'n' .. round
            end
            end)
            for _, tag in ipairs(tags) do
                local expected = scan(tag)
                local got = collection:GetTagged(tag)
                local count = 0
                for _ in pairs(expected) do count += 1 end
                assert(#got == count, ('round %d tag %s: %d vs %d'):format(round, tag, #got, count))
                for _, item in ipairs(got) do
                    assert(expected[item], ('round %d tag %s: unexpected %s'):format(round, tag, item:GetFullName()))
                end
            end
        end
    "#).exec().unwrap();
}

#[test]
fn text_service_get_text_size_coerces_font_enum_strings_numbers_and_rejects_invalid() {
    use crate::engine_services::{TextRequest, TextServiceBackend};
    use std::sync::{Arc, Mutex};

    struct RecordingBackend(Arc<Mutex<Vec<(String, i64, i64)>>>);
    impl TextServiceBackend for RecordingBackend {
        fn handle(&self, request: &TextRequest) -> Result<serde_json::Value, String> {
            let TextRequest::Bounds { payload, .. } = request else {
                return Err("unexpected request kind".into());
            };
            let font = &payload["font"];
            self.0.lock().unwrap().push((
                font["family"].as_str().unwrap().to_owned(),
                font["weight"].as_i64().unwrap(),
                font["style"].as_i64().unwrap(),
            ));
            Ok(json!([48.0, 16.0]))
        }
    }

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let measure_ctx = crate::engine_text_measure::Context::new(Some(Arc::new(RecordingBackend(
        recorded.clone(),
    ))));
    let _scope = crate::engine_text_measure::enter(&measure_ctx);

    let snapshot = json!({"version":1,"sequence":1,"services":{"TextService":"text"},"nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{},"server_owned":true},
        {"id":"text","class_name":"TextService","name":"TextService","parent":"game","properties":{},"server_owned":true}
    ]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let lua = Lua::new();
    super::numeric::install(&lua).unwrap();
    super::enums::install(&lua).unwrap();
    super::misc_values::install(&lua, &world).unwrap();
    world::install(&lua, &world).unwrap();
    signals::install(&lua, &world).unwrap();
    services::install(&lua, &world).unwrap();

    lua.load(
        r#"
        local textService = game:GetService("TextService")
        local frame = Vector2.new(200, 200)

        local byEnum = textService:GetTextSize("Hello", 16, Enum.Font.Oswald, frame)
        local byName = textService:GetTextSize("Hello", 16, "Oswald", frame)
        local byNumber = textService:GetTextSize("Hello", 16, 36, frame)
        local byAlias = textService:GetTextSize("Hello", 16, "GothamSemibold", frame)
        assert(byEnum == byName and byName == byNumber)
        assert(byAlias.X > 0 and byAlias.Y > 0)

        -- Shadowing global Font must not break GetTextSize.
        Font = {}
        local afterShadow = textService:GetTextSize("Hello", 16, "SourceSans", frame)
        assert(afterShadow.X > 0 and afterShadow.Y > 0)

        for _, bad in {Enum.Font.Unknown, "Unknown", 100, "NotAFont", Enum.Material.Plastic} do
            local ok = pcall(function()
                return textService:GetTextSize("Hello", 16, bad, frame)
            end)
            assert(not ok, "expected invalid font argument to fail: " .. tostring(bad))
        end
        local okNil = pcall(function()
            return textService:GetTextSize("Hello", 16, nil, frame)
        end)
        assert(not okNil, "expected nil font argument to fail")
    "#,
    )
    .exec()
    .unwrap();

    let calls = recorded.lock().unwrap();
    assert_eq!(
        *calls,
        vec![
            ("rbxasset://fonts/families/Oswald.json".into(), 400, 0),
            ("rbxasset://fonts/families/GothamSSm.json".into(), 500, 0),
            ("rbxasset://fonts/families/SourceSansPro.json".into(), 400, 0),
        ]
    );
}
