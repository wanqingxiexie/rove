use super::{host_io_bindings as host, scheduler, world};
use mlua::{Lua, MultiValue};
use serde_json::json;
use std::{
    cell::RefCell,
    io::{Read, Write},
    net::TcpListener,
    rc::Rc,
    time::{Duration, Instant},
};

fn fixture() -> (Lua, world::WorldRef, scheduler::SchedulerRef) {
    let lua = Lua::new();
    let world = Rc::new(RefCell::new(
        world::World::from_snapshot(
            &json!({
                "version":1,"sequence":0,"nodes":[{"id":"game","class_name":"DataModel",
                "name":"game","parent":null,"properties":{}}]
            }),
            None,
        )
        .unwrap(),
    ));
    let scheduler = Rc::new(RefCell::new(scheduler::Scheduler::new()));
    scheduler::install(&lua, &scheduler).unwrap();
    super::install_bindings(&lua, &world).unwrap();
    (lua, world, scheduler)
}

fn drive(lua: &Lua, scheduler: &scheduler::SchedulerRef, thread: &mlua::Thread) -> MultiValue {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        host::pump(lua).unwrap();
        scheduler::step(lua, scheduler, Instant::now(), Duration::from_millis(10));
        match scheduler::take_outcome(scheduler, thread) {
            Some(scheduler::TaskOutcome::Completed(values)) => return values,
            Some(scheduler::TaskOutcome::Error(error)) => panic!("host call failed: {error}"),
            _ => {}
        }
        assert!(
            Instant::now() < deadline,
            "local host operation did not finish"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn http_await_uses_local_worker_and_preserves_binary_body() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/test", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut input = Vec::new();
        while !input.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            input.push(byte[0]);
            assert!(input.len() < 16_384);
        }
        let request = String::from_utf8_lossy(&input).to_lowercase();
        assert!(!request.contains("\r\ncookie:"));
        assert!(!request.contains("\r\nauthorization:"));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\na\0b")
            .unwrap();
    });
    let (lua, _world, scheduler) = fixture();
    let function = lua
        .load("local url=...; local r=request({Url=url}); return r.StatusCode, r.Body")
        .into_function()
        .unwrap();
    let task = scheduler::enqueue_with_policy(
        &lua,
        function,
        MultiValue::from_vec(vec![mlua::Value::String(lua.create_string(url).unwrap())]),
        scheduler::TaskPolicy::default(),
    )
    .unwrap();
    let result = drive(&lua, &scheduler, &task);
    assert_eq!(result[0].as_i64(), Some(200));
    assert_eq!(result[1].as_string().unwrap().as_bytes().as_ref(), b"a\0b");
    host::close(&lua);
    server.join().unwrap();
}

#[test]
fn websocket_delivers_buffered_frames_and_binary_echo_then_closes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/echo", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut socket = tungstenite::accept(stream).unwrap();
        socket
            .send(tungstenite::Message::Text("ready".into()))
            .unwrap();
        let message = socket.read().unwrap();
        assert!(message.is_binary());
        socket.send(message).unwrap();
        assert!(socket.read().unwrap().is_close());
    });
    let (lua, _world, scheduler) = fixture();
    let function = lua
        .load(
            r#"
        local socket = WebSocket.connect(...)
        local messages, closes = {}, 0
        socket.OnMessage:Connect(function(data) table.insert(messages,data) end)
        socket.OnClose:Connect(function() closes += 1 end)
        socket:Send("a\0b", true)
        while #messages < 2 do task.wait(0.002) end
        socket:Close()
        task.wait(0)
        return messages[1], messages[2], closes
    "#,
        )
        .into_function()
        .unwrap();
    let task = scheduler::enqueue_with_policy(
        &lua,
        function,
        MultiValue::from_vec(vec![mlua::Value::String(lua.create_string(url).unwrap())]),
        scheduler::TaskPolicy::default(),
    )
    .unwrap();
    let result = drive(&lua, &scheduler, &task);
    assert_eq!(result[0].as_string().unwrap().to_str().unwrap(), "ready");
    assert_eq!(result[1].as_string().unwrap().as_bytes().as_ref(), b"a\0b");
    assert_eq!(result[2].as_i64(), Some(1));
    host::close(&lua);
    server.join().unwrap();
}

#[test]
fn console_input_resumes_only_the_pending_request_and_destroy_wakes_waiters() {
    let (lua, _world, scheduler) = fixture();
    let function = lua.load("return rconsoleinput()").into_function().unwrap();
    let task = scheduler::enqueue_with_policy(
        &lua,
        function,
        MultiValue::new(),
        scheduler::TaskPolicy::default(),
    )
    .unwrap();
    scheduler::step(&lua, &scheduler, Instant::now(), Duration::from_millis(20));
    let events = host::drain(&lua);
    let id = events
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "input")
        .unwrap()["id"]
        .as_u64()
        .unwrap();
    assert!(host::command(&lua, &json!({"action":"input","id":id+1,"text":"wrong"})).is_err());
    host::command(&lua, &json!({"action":"input","id":id,"text":"answer"})).unwrap();
    let result = drive(&lua, &scheduler, &task);
    assert_eq!(result[0].as_string().unwrap().to_str().unwrap(), "answer");
    let function = lua
        .load("return pcall(rconsoleinput)")
        .into_function()
        .unwrap();
    let task = scheduler::enqueue_with_policy(
        &lua,
        function,
        MultiValue::new(),
        scheduler::TaskPolicy::default(),
    )
    .unwrap();
    scheduler::step(&lua, &scheduler, Instant::now(), Duration::from_millis(20));
    lua.load("rconsoledestroy()").exec().unwrap();
    let result = drive(&lua, &scheduler, &task);
    assert_eq!(result[0].as_boolean(), Some(false));
    assert!(result[1]
        .as_string()
        .unwrap()
        .to_string_lossy()
        .contains("destroyed"));
    host::close(&lua);
}

#[test]
fn teleport_queue_and_clear_aliases_validate_and_reclaim_capacity() {
    let (lua, _world, _scheduler) = fixture();
    lua.load(
        r#"
        assert(rawequal(queue_on_teleport, queueonteleport))
        assert(rawequal(queue_on_teleport, queueontp))
        assert(rawequal(clearteleportqueue, clear_teleport_queue))
        assert(rawequal(clearteleportqueue, cleartpqueue))
        assert(rawequal(clearteleportqueue, clear_queue_on_teleport))
        assert(rawequal(clearteleportqueue, clearqueueonteleport))

        queue_on_teleport("return 'first'")
        queueonteleport("return 'second'")
        assert(not pcall(queue_on_teleport, "if then syntax error"))

        local queued = getteleportqueue()
        assert(#queued == 2 and queued[1] == "return 'first'" and queued[2] == "return 'second'")
    "#,
    )
    .exec()
    .unwrap();

    let peek = host::command(&lua, &json!({ "action": "teleport_peek" })).unwrap();
    let peek_items = peek.as_array().unwrap();
    assert_eq!(peek_items.len(), 2);
    assert_eq!(peek_items[0]["source"], "return 'first'");
    assert_eq!(peek_items[1]["source"], "return 'second'");
    assert_eq!(
        host::command(&lua, &json!({ "action": "state" })).unwrap()["queued_scripts"],
        2
    );

    lua.load("clearteleportqueue(); assert(#getteleportqueue() == 0)")
        .exec()
        .unwrap();
    assert_eq!(
        host::command(&lua, &json!({ "action": "teleport_peek" }))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        host::command(&lua, &json!({ "action": "state" })).unwrap()["queued_scripts"],
        0
    );

    // Fill the 16-entry teleport queue, clear via clear_teleport_queue, and verify capacity resets.
    lua.load(
        r#"
        for idx = 1, 16 do
            queue_on_teleport("return " .. tostring(idx))
        end
        assert(#getteleportqueue() == 16)
        assert(not pcall(queue_on_teleport, "return 17"))
        clear_teleport_queue()
        assert(#getteleportqueue() == 0)
        queueonteleport("return 'after_clear'")
        local after = getteleportqueue()
        assert(#after == 1 and after[1] == "return 'after_clear'")
    "#,
    )
    .exec()
    .unwrap();
    host::close(&lua);
}

#[test]
fn host_io_closures_are_marked_executor_and_excluded_from_getrenv_and_filtergc() {
    let (lua, _world, _scheduler) = fixture();
    let ok: bool = lua
        .load(
            r#"
            local host_closures = {
                request, http_request, http.request,
                HttpGet, httpget, http.HttpGet,
                game.HttpGet, game.HttpGetAsync,
                decompile,
                WebSocket.connect, WebSocket.Connect,
                queue_on_teleport, queueonteleport, queueontp,
                clearteleportqueue, clear_teleport_queue, cleartpqueue,
                clear_queue_on_teleport, clearqueueonteleport, getteleportqueue,
                setclipboard, toclipboard, setrbxclipboard,
                rconsoleprint, consoleprint, rprintconsole, printconsole,
                rconsolewarn, consolewarn, rconsoleinfo, consoleinfo,
                rconsoleerror, rconsoleerr, consoleerror,
                rconsolecreate, consolecreate, rconsoleshow,
                rconsolehide, consolehide,
                rconsoleclear, consoleclear,
                rconsolesettitle, rconsolename, consolesettitle,
                rconsolereset, rconsoledestroy, consoledestroy,
                rconsoleinput, consoleinput, rconsoleinputsubmit,
            }
            for idx, fn_val in ipairs(host_closures) do
                assert(type(fn_val) == "function", "missing host I/O closure at index " .. tostring(idx))
                assert(isexecutorclosure(fn_val), "unmarked host I/O closure at index " .. tostring(idx))
                assert(checkclosure(fn_val), "checkclosure false on host I/O closure at index " .. tostring(idx))
                assert(isourclosure(fn_val), "isourclosure false on host I/O closure at index " .. tostring(idx))
                assert(iscclosure(fn_val), "host I/O closure must be C closure at index " .. tostring(idx))
                assert(not islclosure(fn_val), "host I/O closure must not be L closure at index " .. tostring(idx))
                assert(not pcall(debug.getupvalues, fn_val), "host I/O closure must reject debug.getupvalues at index " .. tostring(idx))
            end
            local ok_req, err_req = pcall(request, 123)
            assert(not ok_req and type(err_req) == "string")
            local ok_ws, err_ws = pcall(WebSocket.connect, 123)
            assert(not ok_ws and type(err_ws) == "string")
            local ok_dec, err_dec = pcall(decompile, {})
            assert(not ok_dec and type(err_dec) == "string")

            local renv = getrenv()
            for _, forbidden in ipairs({
                "request", "http_request", "http", "HttpGet", "httpget",
                "decompile", "WebSocket", "Websocket", "websocket", "ws",
                "queue_on_teleport", "queueonteleport", "queueontp",
                "clearteleportqueue", "clear_teleport_queue", "cleartpqueue",
                "clear_queue_on_teleport", "clearqueueonteleport", "getteleportqueue",
                "setclipboard", "toclipboard", "setrbxclipboard",
                "rconsoleprint", "consoleprint", "rprintconsole", "printconsole",
                "rconsolewarn", "consolewarn", "rconsoleinfo", "consoleinfo",
                "rconsoleerror", "rconsoleerr", "consoleerror",
                "rconsolecreate", "consolecreate", "rconsoleshow",
                "rconsolehide", "consolehide",
                "rconsoleclear", "consoleclear",
                "rconsolesettitle", "rconsolename", "consolesettitle",
                "rconsolereset", "rconsoledestroy", "consoledestroy",
                "rconsoleinput", "consoleinput", "rconsoleinputsubmit",
            }) do
                assert(renv[forbidden] == nil, "host I/O symbol leaked into getrenv: " .. forbidden)
            end

            assert(debug.info(request, "n") == "request")
            assert(debug.info(decompile, "n") == "decompile")
            assert(debug.info(WebSocket.connect, "n") == "connect")
            assert(rawequal(request, http_request) and rawequal(request, http.request))
            assert(rawequal(rconsoleinput, consoleinput))
            assert(rawequal(WebSocket.connect, WebSocket.Connect))
            assert(rawequal(HttpGet, httpget) and rawequal(HttpGet, http.HttpGet))

            local non_executor_functions = filtergc("function")
            for _, candidate in ipairs(non_executor_functions) do
                assert(not isexecutorclosure(candidate), "filtergc returned an executor closure")
                assert(debug.info(candidate, "s") ~= "=local-host-io", "inner host-io Lua wrapper leaked")
                assert(candidate ~= request and candidate ~= decompile and candidate ~= WebSocket.connect)
                assert(candidate ~= rconsoleinput and candidate ~= queue_on_teleport)
                assert(candidate ~= clearteleportqueue)
            end
            return true
        "#,
        )
        .eval()
        .unwrap();
    assert!(ok);
    host::close(&lua);
}
