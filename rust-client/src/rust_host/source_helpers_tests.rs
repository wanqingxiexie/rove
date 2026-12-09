use super::*;
use crate::rust_host::world::World;
use serde_json::json;
use std::{cell::RefCell, rc::Rc};

fn test_lua() -> (Lua, WorldRef) {
    let lua = Lua::new();
    let world = Rc::new(RefCell::new(
        World::from_snapshot(&json!({"version":1,"sequence":0,"nodes": []}), None).unwrap(),
    ));
    super::super::integrity::install(&lua).unwrap();
    install(&lua, &world).unwrap();
    (lua, world)
}

#[test]
fn session_environments_keep_identity_and_are_isolated() {
    let (lua, _) = test_lua();
    lua.load("shared.answer = 42; getgenv().local_value = 9")
        .exec()
        .unwrap();
    assert_eq!(lua.load("shared.answer").eval::<i64>().unwrap(), 42);
    assert_eq!(lua.load("getgenv().local_value").eval::<i64>().unwrap(), 9);
}

#[test]
fn loadstring_compiles_and_returns_lua_error_pair_on_bad_source() {
    let (lua, _) = test_lua();
    assert_eq!(
        lua.load("local f = assert(loadstring('return 19')); return f()")
            .eval::<i64>()
            .unwrap(),
        19
    );
    let (is_nil, has_error): (bool, bool) = lua
        .load("local f,e=loadstring('local ='); return f==nil, type(e)=='string'")
        .eval()
        .unwrap();
    assert!(is_nil && has_error);
}

#[test]
fn workspace_files_are_vm_local_and_reject_escape_paths() {
    let (lua, _) = test_lua();
    lua.load("makefolder('a/b'); writefile('a/b/test.lua','return 7')")
        .exec()
        .unwrap();
    assert_eq!(
        lua.load("assert(isfile('a/b/test.lua')); return dofile('a/b/test.lua')")
            .eval::<i64>()
            .unwrap(),
        7
    );
    assert!(lua.load("writefile('../outside','x')").exec().is_err());
    assert!(lua
        .load("return isfile('../outside')")
        .eval::<bool>()
        .is_err());
}

#[test]
fn local_print_and_clipboard_are_captured_without_os_side_effects() {
    let (lua, _) = test_lua();
    lua.load("print('hello', 5); warn('careful'); setclipboard('local only')")
        .exec()
        .unwrap();
    let clipboard: String = lua.load("return getclipboard()").eval().unwrap();
    assert_eq!(clipboard, "local only");
    let messages: Table = lua.load("return takeconsole()").eval().unwrap();
    assert_eq!(
        messages
            .raw_get::<Table>(1)
            .unwrap()
            .get::<String>("text")
            .unwrap(),
        // Roblox (checked): print joins with spaces.
        "hello 5"
    );
    assert_eq!(
        messages
            .raw_get::<Table>(2)
            .unwrap()
            .get::<String>("level")
            .unwrap(),
        "warn"
    );
}

#[test]
fn json_helpers_use_the_registered_world_value_codec() {
    let (lua, _) = test_lua();
    let result: String = lua
        .load("return jsonencode({x=3, ok=true})")
        .eval()
        .unwrap();
    assert!(result.contains("\"x\":3"));
    assert_eq!(
        lua.load("local t=jsondecode('{\"x\":3}'); return t.x")
            .eval::<i64>()
            .unwrap(),
        3
    );
}

#[test]
fn base64_and_sha256_use_bounded_rust_codecs() {
    let (lua, _) = test_lua();
    assert_eq!(
        lua.load("return base64decode(base64encode('hi'))")
            .eval::<String>()
            .unwrap(),
        "hi"
    );
    assert_eq!(
        lua.load("return crypt.hash('abc','sha256')")
            .eval::<String>()
            .unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        lua.load("return crypt.hash('abc','blake3')")
            .eval::<String>()
            .unwrap(),
        "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
    );
}

#[test]
fn custom_asset_resolution_is_workspace_scoped() {
    let (lua, _) = test_lua();
    lua.load("writefile('folder/a b.png','asset')")
        .exec()
        .unwrap();
    let uri: String = lua
        .load("return getcustomasset('folder/a b.png')")
        .eval()
        .unwrap();
    assert_eq!(resolve_workspace_asset(&lua, &uri).unwrap(), b"asset");
    assert!(resolve_workspace_asset(&lua, "rbxasset://workspace/../../secret").is_none());
}

#[test]
fn lz4_raw_codec_roundtrips_and_checks_declared_size() {
    let (lua, _) = test_lua();
    assert_eq!(
        lua.load("return lz4decompress(lz4compress('hello'))")
            .eval::<String>()
            .unwrap(),
        "hello"
    );
    assert!(lua
        .load("return lz4decompress(lz4compress('hello'), 4)")
        .eval::<String>()
        .is_err());
    assert!(lua
        .load("return lz4decompress('\\0\\0\\0')")
        .eval::<String>()
        .is_err());

    // Verify match lengths 15..=18 (4-bit nibbles 11..=14) do not read
    // spurious length-extension bytes.
    for match_len in 15usize..=18 {
        let nibble = (match_len - 4) as u8;
        let mut block = Vec::new();
        // 1 literal 'a', then a match of `match_len` at offset 1, then 12 terminal literals.
        block.push((1u8 << 4) | nibble);
        block.push(b'a');
        block.extend_from_slice(&1u16.to_le_bytes());
        block.push(12u8 << 4);
        block.extend_from_slice(b"123456789012");
        let out = lz4_decompress(&block).unwrap();
        let mut expected = vec![b'a'; 1 + match_len];
        expected.extend_from_slice(b"123456789012");
        assert_eq!(out, expected, "match_len={match_len}");
    }
}

#[test]
fn lz4_compress_achieves_real_compression_and_roundtrips_edges_and_256k_boundary() {
    let (lua, _) = test_lua();

    // Exhaustive edge lengths 0..=64 across RLE, phrase-repeating, and pseudo-random patterns.
    let mut prng = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next_byte = || -> u8 {
        prng ^= prng << 13;
        prng ^= prng >> 7;
        prng ^= prng << 17;
        (prng & 0xff) as u8
    };
    for len in 0usize..=64 {
        let rle = vec![b'x'; len];
        let phrase: Vec<u8> = b"rove-lz4-block!"
            .iter()
            .copied()
            .cycle()
            .take(len)
            .collect();
        let random: Vec<u8> = (0..len).map(|_| next_byte()).collect();
        for (kind, sample) in [("rle", rle), ("phrase", phrase), ("random", random)] {
            let compressed = lz4_compress(&sample).unwrap();
            let roundtrip = lz4_decompress(&compressed).unwrap();
            assert_eq!(roundtrip, sample, "kind={kind} len={len}");

            lua.globals()
                .set("sample_bytes", lua.create_string(&sample).unwrap())
                .unwrap();
            let lua_roundtrip: mlua::LuaString = lua
                .load("return lz4decompress(lz4compress(sample_bytes), #sample_bytes)")
                .eval()
                .unwrap();
            assert_eq!(
                lua_roundtrip.as_bytes().as_ref(),
                sample.as_slice(),
                "lua roundtrip kind={kind} len={len}"
            );
        }
    }

    // Extension-byte boundaries on literals and match lengths.
    for (lit_prefix_len, repeat_len) in [
        (0usize, 19usize),
        (14, 18),
        (15, 19),
        (16, 20),
        (269, 273),
        (270, 274),
        (271, 275),
        (600, 600),
    ] {
        let mut data = Vec::with_capacity(lit_prefix_len + repeat_len + 16);
        for i in 0..lit_prefix_len {
            data.push(((i * 73 + 19) & 0xff) as u8);
        }
        for i in 0..repeat_len {
            data.push(b"ABCD"[i % 4]);
        }
        data.extend_from_slice(b"terminal_tail_12");
        let compressed = lz4_compress(&data).unwrap();
        assert_eq!(lz4_decompress(&compressed).unwrap(), data);
    }

    // 16 KiB repetitive structured input must genuinely compress much smaller than input.
    let record = b"{\"class\":\"Part\",\"anchored\":false,\"position\":[12.5,64.0,-32.25],\"tag\":\"rove\"}";
    let mut repetitive_16k = Vec::with_capacity(16 * 1024);
    while repetitive_16k.len() + record.len() <= 16 * 1024 {
        repetitive_16k.extend_from_slice(record);
    }
    repetitive_16k.resize(16 * 1024, b'.');
    let compressed_16k = lz4_compress(&repetitive_16k).unwrap();
    assert!(
        compressed_16k.len() < repetitive_16k.len() / 8,
        "expected strong compression on 16 KiB repetitive payload: {} vs {}",
        compressed_16k.len(),
        repetitive_16k.len()
    );
    assert_eq!(lz4_decompress(&compressed_16k).unwrap(), repetitive_16k);

    // 96 KiB input exercising >64 KiB match offset window limits cleanly.
    let mut windowed = Vec::with_capacity(96 * 1024);
    windowed.extend_from_slice(b"HEADER_MARKER_1234567890_UNIQUE!");
    while windowed.len() < 70 * 1024 {
        windowed.push(next_byte());
    }
    windowed.extend_from_slice(b"HEADER_MARKER_1234567890_UNIQUE!");
    windowed.resize(96 * 1024, b'Z');
    let compressed_windowed = lz4_compress(&windowed).unwrap();
    assert_eq!(lz4_decompress(&compressed_windowed).unwrap(), windowed);

    // Exact 256 KiB boundary roundtrips (both highly compressible and incompressible) + >256 KiB rejection.
    let max_repetitive: Vec<u8> = b"0123456789abcdef_rove_lz4_256k__"
        .iter()
        .copied()
        .cycle()
        .take(256 * 1024)
        .collect();
    let compressed_max_rep = lz4_compress(&max_repetitive).unwrap();
    assert!(compressed_max_rep.len() < 4096);
    assert_eq!(lz4_decompress(&compressed_max_rep).unwrap(), max_repetitive);

    let max_random: Vec<u8> = (0..256 * 1024).map(|_| next_byte()).collect();
    let compressed_max_rand = lz4_compress(&max_random).unwrap();
    assert_eq!(lz4_decompress(&compressed_max_rand).unwrap(), max_random);

    let oversized = vec![b'a'; 256 * 1024 + 1];
    assert!(lz4_compress(&oversized).is_err());
    lua.globals()
        .set("oversized_bytes", lua.create_string(&oversized).unwrap())
        .unwrap();
    assert!(lua
        .load("return lz4compress(oversized_bytes)")
        .eval::<mlua::LuaString>()
        .is_err());
}

#[test]
fn clipboard_and_base64_aliases_share_closures_and_roundtrip_binary() {
    let (lua, _) = test_lua();
    let ok: bool = lua
        .load(
            r#"
        assert(rawequal(setclipboard, toclipboard))
        assert(rawequal(setclipboard, setrbxclipboard))
        toclipboard("from_toclipboard")
        assert(getclipboard() == "from_toclipboard")
        setrbxclipboard("from_setrbxclipboard")
        assert(getclipboard() == "from_setrbxclipboard")

        assert(rawequal(base64encode, base64_encode))
        assert(rawequal(base64encode, base64.encode))
        assert(rawequal(base64encode, crypt.base64encode))
        assert(rawequal(base64encode, crypt.base64_encode))
        assert(rawequal(base64encode, crypt.base64.encode))

        assert(rawequal(base64decode, base64_decode))
        assert(rawequal(base64decode, base64.decode))
        assert(rawequal(base64decode, crypt.base64decode))
        assert(rawequal(base64decode, crypt.base64_decode))
        assert(rawequal(base64decode, crypt.base64.decode))

        local raw = "\0\1\2\253\254\255binary\0payload"
        local encoded = base64_encode(raw)
        assert(base64.encode(raw) == encoded)
        assert(crypt.base64_encode(raw) == encoded)
        assert(base64_decode(encoded) == raw)
        assert(base64.decode(encoded) == raw)
        assert(crypt.base64decode(encoded) == raw)
        assert(crypt.base64_decode(encoded) == raw)
        return true
    "#,
        )
        .eval()
        .unwrap();
    assert!(ok);
    assert_eq!(
        clipboard_text(&lua).as_deref(),
        Some("from_setrbxclipboard")
    );
}

#[test]
fn executor_closures_are_marked_while_engine_globals_stay_unmarked_and_isolated() {
    let lua = Lua::new();
    let world = Rc::new(RefCell::new(
        World::from_snapshot(&json!({"version":1,"sequence":0,"nodes": []}), None).unwrap(),
    ));
    super::super::integrity::install(&lua).unwrap();
    super::super::scheduler::install(
        &lua,
        &Rc::new(RefCell::new(super::super::scheduler::Scheduler::new())),
    )
    .unwrap();
    super::super::closures::install(&lua).unwrap();
    super::super::world::install(&lua, &world).unwrap();
    install(&lua, &world).unwrap();
    super::super::lifecycle::install(&lua, &world).unwrap();

    let ok: bool = lua
        .load(
            r#"
        local executor_fns = {
            getgenv, loadstring, printidentity, takeconsole,
            setclipboard, toclipboard, setrbxclipboard, getclipboard,
            isfile, isfolder, makefolder, readfile, readfilechunk,
            getfileinfo, setworkspacequota, writefile, appendfile,
            listfiles, delfile, delfolder, loadfile, dofile,
            getcustomasset, getcustomassetdata,
            jsonencode, jsondecode,
            base64encode, base64_encode, base64.encode,
            base64decode, base64_decode, base64.decode,
            zstdcompress, zstddecompress, lz4compress, lz4decompress,
            hmac, crypt.hash, crypt.hmac, crypt.generatebytes,
            crypt.generatekey, crypt.encrypt, crypt.decrypt,
            crypt.base64encode, crypt.base64decode,
            crypt.base64_encode, crypt.base64_decode,
            fs.readfile, filesystem.writefile,
            saveinstance, saveplace, GetObjects,
            getfflag, setfflag, messagebox,
        }
        for index, fn_val in ipairs(executor_fns) do
            assert(type(fn_val) == "function", "missing function at " .. tostring(index))
            assert(isexecutorclosure(fn_val), "expected executor closure at " .. tostring(index))
        end

        writefile("exec_chunk.lua", "return 123")
        local compiled_str = assert(loadstring("return 456"))
        local compiled_file = assert(loadfile("exec_chunk.lua"))
        assert(isexecutorclosure(compiled_str))
        assert(isexecutorclosure(compiled_file))

        local engine_fns = {
            print, warn, tick, time, collectgarbage, require,
            tostring, tonumber, type, typeof, pcall, xpcall,
            math.sin, string.sub, table.insert, Instance.new,
        }
        for index, fn_val in ipairs(engine_fns) do
            assert(type(fn_val) == "function", "missing engine function at " .. tostring(index))
            assert(not isexecutorclosure(fn_val), "engine function marked at " .. tostring(index))
        end

        local renv = getrenv()
        for _, forbidden in ipairs({
            "getgenv", "getrenv", "readfile", "writefile",
            "setclipboard", "toclipboard", "setrbxclipboard", "getclipboard",
            "base64encode", "base64_encode", "base64", "crypt",
            "lz4compress", "lz4decompress", "zstdcompress", "zstddecompress",
            "jsonencode", "jsondecode", "fs", "filesystem",
            "saveinstance", "saveplace", "GetObjects",
            "getfflag", "setfflag", "messagebox",
        }) do
            assert(renv[forbidden] == nil, "leaked into getrenv: " .. forbidden)
        end
        assert(renv.print == print and renv.warn == warn and renv.tick == tick and renv.time == time)
        -- Roblox's disabled loadstring, not the executor's.
        assert(renv.loadstring ~= loadstring and select(2, pcall(renv.loadstring, "return 1")):find("not available"))
        return true
    "#,
        )
        .eval()
        .unwrap();
    assert!(ok);
}

#[test]
fn fflags_strip_prefixes_enforce_512_cap_and_messagebox_records_headless_notice() {
    let (lua, _) = test_lua();
    let ok: bool = lua
        .load(
            r#"
        assert(getfflag("DebugTest") == nil)
        assert(getfflag("FFlagDebugTest") == nil)
        assert(setfflag("DebugTest", "true") == true)
        assert(getfflag("DebugTest") == "true")
        assert(getfflag("FFlagDebugTest") == "true")
        assert(getfflag("DFFlagDebugTest") == "true")

        assert(setfflag("DFIntMaxFrameRate", 240) == true)
        assert(getfflag("MaxFrameRate") == 240)
        assert(getfflag("FIntMaxFrameRate") == 240)
        assert(getfflag("DFIntMaxFrameRate") == 240)

        assert(setfflag("FStringRegionTag", "us-west") == true)
        assert(getfflag("DFStringRegionTag") == "us-west")
        assert(getfflag("RegionTag") == "us-west")

        assert(setfflag("BoolFlagTest", false) == true)
        assert(getfflag("FFlagBoolFlagTest") == false)

        -- Fill remaining slots up to 512 distinct normalized keys.
        for idx = 5, 512 do
            assert(setfflag("FFlagSlot_" .. tostring(idx), tostring(idx)) == true)
        end
        -- Updating an existing key at capacity succeeds, while a 513th distinct key errors.
        assert(setfflag("DebugTest", "updated") == true)
        assert(getfflag("FFlagDebugTest") == "updated")
        assert(not pcall(setfflag, "FFlagOverflow_513", "1"))
        assert(not pcall(getfflag, ""))
        assert(not pcall(setfflag, "BadTable", {}))

        assert(messagebox("Operation completed", "Rove", 0) == 1)
        assert(messagebox("Headless notice") == 1)
        assert(not pcall(messagebox, 123))
        assert(not pcall(messagebox, "txt", 456))
        assert(not pcall(messagebox, "txt", "cap", "not_int"))

        local logs = takeconsole()
        assert(#logs == 2)
        assert(logs[1].level == "info" and logs[1].text == "[Rove] Operation completed")
        assert(logs[2].level == "info" and logs[2].text == "Headless notice")
        return true
    "#,
        )
        .eval()
        .unwrap();
    assert!(ok);
}

#[test]
fn saveinstance_and_getobjects_roundtrip_hierarchy_refs_properties_and_options() {
    let lua = Lua::new();
    let world = Rc::new(RefCell::new(
        World::from_snapshot(
            &json!({
                "version": 1,
                "sequence": 1,
                "local_player": "plr1",
                "services": {
                    "Workspace": "ws",
                    "Players": "players"
                },
                "nodes": [
                    {
                        "id": "game",
                        "class_name": "DataModel",
                        "name": "Game",
                        "parent": null,
                        "properties": {}
                    },
                    {
                        "id": "ws",
                        "class_name": "Workspace",
                        "name": "Workspace",
                        "parent": "game",
                        "properties": {}
                    },
                    {
                        "id": "players",
                        "class_name": "Players",
                        "name": "Players",
                        "parent": "game",
                        "properties": { "LocalPlayer": { "$ref": "plr1" } }
                    },
                    {
                        "id": "plr1",
                        "class_name": "Player",
                        "name": "LocalHero",
                        "parent": "players",
                        "properties": {
                            "UserId": 1001,
                            "Character": { "$ref": "char1" }
                        }
                    },
                    {
                        "id": "char1",
                        "class_name": "Model",
                        "name": "LocalHero",
                        "parent": "ws",
                        "properties": {}
                    },
                    {
                        "id": "char_hrp",
                        "class_name": "Part",
                        "name": "HumanoidRootPart",
                        "parent": "char1",
                        "properties": {
                            "Size": { "$vector3": [2.0, 2.0, 1.0] },
                            "CFrame": {
                                "$cframe": {
                                    "position": [0.0, 5.0, 0.0],
                                    "rotation": [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]
                                }
                            }
                        }
                    }
                ]
            }),
            None,
        )
        .unwrap(),
    ));
    let scheduler = Rc::new(RefCell::new(super::super::scheduler::Scheduler::new()));
    super::super::scheduler::install(&lua, &scheduler).unwrap();
    super::super::install_bindings(&lua, &world).unwrap();

    let ok: bool = lua
        .load(
            r#"
        assert(rawequal(saveinstance, saveplace))
        assert(isexecutorclosure(saveinstance))
        assert(iscclosure(saveinstance))
        assert(not pcall(debug.getupvalues, saveinstance))
        assert(isexecutorclosure(synsaveinstance))
        assert(iscclosure(synsaveinstance))
        assert(not pcall(debug.getupvalues, synsaveinstance))
        assert(isexecutorclosure(GetObjects))
        assert(isexecutorclosure(game.GetObjects))

        -- Build a 3D Model + GUI + Script hierarchy with Ref links.
        local model = Instance.new("Model", workspace)
        model.Name = "Fortress"

        local core = Instance.new("Part", model)
        core.Name = "Core"
        core.Size = Vector3.new(8, 4, 12)
        local expectedCf = CFrame.new(15, 25, -35) * CFrame.Angles(0, math.pi / 2, 0)
        core.CFrame = expectedCf
        core.Anchored = true
        core.CanCollide = false
        core.Transparency = 0.25
        core.Color = Color3.fromRGB(64, 128, 255)
        core.Material = Enum.Material.Neon
        core.Shape = Enum.PartType.Block
        model.PrimaryPart = core

        local turret = Instance.new("Part", model)
        turret.Name = "Turret"
        turret.Size = Vector3.new(2, 6, 2)
        turret.CFrame = CFrame.new(15, 30, -35)
        turret.Anchored = false
        turret.CanCollide = true
        turret.Shape = Enum.PartType.Cylinder

        local att0 = Instance.new("Attachment", core)
        att0.Name = "CoreAtt"
        att0.CFrame = CFrame.new(0, 2, 0)

        local att1 = Instance.new("Attachment", turret)
        att1.Name = "TurretAtt"
        att1.CFrame = CFrame.new(0, -3, 0)

        local weld = Instance.new("WeldConstraint", model)
        weld.Name = "CoreTurretWeld"
        weld.Part0 = core
        weld.Part1 = turret

        local align = Instance.new("AlignPosition", model)
        align.Name = "TurretAlign"
        align.Attachment0 = att0
        align.Attachment1 = att1

        local gui = Instance.new("ScreenGui", model)
        gui.Name = "FortressHud"
        local panel = Instance.new("Frame", gui)
        panel.Name = "MainPanel"
        panel.Size = UDim2.new(0.5, 120, 0.25, 40)
        panel.Position = UDim2.new(0.1, 8, 0.2, 16)
        panel.AnchorPoint = Vector2.new(0.5, 0.5)
        panel.BackgroundColor3 = Color3.new(0.2, 0.4, 0.8)

        local label = Instance.new("TextLabel", panel)
        label.Name = "StatusLabel"
        label.Text = "Shield <100%> & 'Online'"
        label.TextSize = 22
        label.TextXAlignment = Enum.TextXAlignment.Left

        local icon = Instance.new("ImageLabel", panel)
        icon.Name = "BadgeIcon"
        icon.Image = "rbxassetid://987654321"

        local ls = Instance.new("LocalScript", model)
        ls.Name = "Controller"
        ls.Source = "local status = 'ready & <ok>'\nreturn status"

        -- Rove's own writer; plain saveinstance runs UniversalSynSaveInstance.
        local savedPath = saveinstance(model, { FilePath = "models/fortress.rbxmx", Native = true })
        assert(savedPath == "models/fortress.rbxmx")
        assert(isfile("models/fortress.rbxmx"))

        local xml = readfile("models/fortress.rbxmx")
        assert(xml:find('<roblox xmlns:xmime="http://www.w3.org/2005/05/xmlmime" version="4">', 1, true) ~= nil)
        assert(xml:find('<CoordinateFrame name="CFrame">', 1, true) ~= nil)
        assert(xml:find('<Content name="Image"><url>rbxassetid://987654321</url></Content>', 1, true) ~= nil)
        assert(xml:find('<ProtectedString name="Source">', 1, true) ~= nil)
        assert(xml:find('<Ref name="PrimaryPart">RBX', 1, true) ~= nil)
        assert(xml:find('<Ref name="Part0">RBX', 1, true) ~= nil)
        assert(xml:find('<Ref name="Attachment0">RBX', 1, true) ~= nil)

        -- Round-trip via game:GetObjects(getcustomasset(...)) and global GetObjects(...).
        local customUri = getcustomasset("models/fortress.rbxmx")
        local loadedList = game:GetObjects(customUri)
        assert(type(loadedList) == "table" and #loadedList == 1)
        local copy = loadedList[1]
        assert(copy.ClassName == "Model" and copy.Name == "Fortress" and copy.Parent == nil)

        local copyCore = copy:FindFirstChild("Core")
        local copyTurret = copy:FindFirstChild("Turret")
        assert(copyCore ~= nil and copyTurret ~= nil)
        assert(copy.PrimaryPart == copyCore)
        assert(copyCore.Size == Vector3.new(8, 4, 12))
        assert(copyCore.CFrame:FuzzyEq(expectedCf))
        assert((copyCore.Position - Vector3.new(15, 25, -35)).Magnitude < 1e-4)
        assert(copyCore.Anchored == true and copyCore.CanCollide == false)
        assert(math.abs(copyCore.Transparency - 0.25) < 1e-5)
        assert(math.abs(copyCore.Color.R - 64 / 255) < 1e-3 and math.abs(copyCore.Color.B - 1) < 1e-3)
        assert(copyCore.Material == Enum.Material.Neon)
        assert(copyTurret.Shape == Enum.PartType.Cylinder)

        local copyWeld = copy:FindFirstChild("CoreTurretWeld")
        assert(copyWeld ~= nil and copyWeld.Part0 == copyCore and copyWeld.Part1 == copyTurret)

        local copyAlign = copy:FindFirstChild("TurretAlign")
        assert(copyAlign ~= nil)
        assert(copyAlign.Attachment0 == copyCore:FindFirstChild("CoreAtt"))
        assert(copyAlign.Attachment1 == copyTurret:FindFirstChild("TurretAtt"))

        local copyPanel = copy:FindFirstChild("FortressHud"):FindFirstChild("MainPanel")
        assert(copyPanel.Size == UDim2.new(0.5, 120, 0.25, 40))
        assert(copyPanel.Position == UDim2.new(0.1, 8, 0.2, 16))
        assert(copyPanel.AnchorPoint == Vector2.new(0.5, 0.5))
        local copyLabel = copyPanel:FindFirstChild("StatusLabel")
        assert(copyLabel.Text == "Shield <100%> & 'Online'")
        assert(copyLabel.TextXAlignment == Enum.TextXAlignment.Left)
        assert(copyPanel:FindFirstChild("BadgeIcon").Image == "rbxassetid://987654321")

        -- Verify re-saving the loaded copy preserves LocalScript Source too.
        local reXml = saveinstance(copy:FindFirstChild("Controller"), {
            FileName = "models/controller_only.rbxmx",
            ReturnString = true,
        })
        assert(reXml:find("ready &amp; &lt;ok&gt;", 1, true) ~= nil)

        -- Also load via relative workspace path using global GetObjects.
        local relLoaded = GetObjects("models/fortress.rbxmx")
        assert(#relLoaded == 1 and relLoaded[1].Name == "Fortress")

        -- Verify Decompile = true, RemovePlayerCharacters = true, NilInstances = true, and default place.rbxlx.
        local orphan = Instance.new("Part")
        orphan.Name = "DetachedOrb"
        local bytecodeMod = Instance.new("ModuleScript", workspace)
        bytecodeMod.Name = "DecompiledModule"
        local origDecompile = decompile
        getgenv().decompile = function(scr)
            if scr == bytecodeMod then
                return "return { answer = 77 }"
            end
            return origDecompile(scr)
        end

        local placeXml = saveplace({
            Decompile = true,
            RemovePlayerCharacters = true,
            NilInstances = true,
            ReturnString = true,
        })
        assert(isfile("place.rbxlx"))
        assert(placeXml:find("HumanoidRootPart", 1, true) == nil)
        assert(placeXml:find("Nil Instances", 1, true) ~= nil)
        assert(placeXml:find("DetachedOrb", 1, true) ~= nil)
        assert(placeXml:find("return { answer = 77 }", 1, true) ~= nil)
        getgenv().decompile = origDecompile

        -- Verify workspace quota enforcement on saveinstance.
        setworkspacequota(131072, 1048576)
        local pad = string.rep("x", 131000)
        -- Fill the workspace to within a byte of its limit.
        for _, size in { 131000, 16384, 1024, 64, 1 } do
            local n = 0
            while n < 64 and pcall(writefile, "pad_" .. size .. "_" .. n .. ".bin", string.rep("x", size)) do
                n += 1
            end
        end
        assert(not pcall(saveinstance, model, { FilePath = "models/over_quota.rbxmx", Native = true }))
        return true
    "#,
        )
        .eval()
        .unwrap();
    assert!(ok);
    super::super::host_io_bindings::close(&lua);
}

#[test]
fn http_post_forwards_post_request_headers_and_isolates_executor_closures() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/submit", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for expected_ct in ["application/json", "text/plain"] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut header_buf = Vec::new();
            while !header_buf.ends_with(b"\r\n\r\n") {
                let mut byte = [0u8; 1];
                stream.read_exact(&mut byte).unwrap();
                header_buf.push(byte[0]);
                assert!(header_buf.len() < 16_384);
            }
            let header_text = String::from_utf8_lossy(&header_buf);
            let header_lower = header_text.to_ascii_lowercase();
            assert!(
                header_text.starts_with("POST /submit HTTP/1.1\r\n"),
                "unexpected request line: {header_text}"
            );
            assert!(
                header_lower.contains(&format!("\r\ncontent-type: {expected_ct}\r\n")),
                "missing expected content-type {expected_ct} in {header_text}"
            );
            let content_len = header_lower
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            let mut body = vec![0u8; content_len];
            stream.read_exact(&mut body).unwrap();
            let reply = format!("ack:{}", String::from_utf8_lossy(&body));
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.len(),
                reply
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });

    let lua = Lua::new();
    let world = Rc::new(RefCell::new(
        World::from_snapshot(
            &json!({
                "version": 1,
                "sequence": 0,
                "nodes": [{
                    "id": "game",
                    "class_name": "DataModel",
                    "name": "game",
                    "parent": null,
                    "properties": {}
                }]
            }),
            None,
        )
        .unwrap(),
    ));
    let scheduler = Rc::new(RefCell::new(super::super::scheduler::Scheduler::new()));
    super::super::scheduler::install(&lua, &scheduler).unwrap();
    super::super::install_bindings(&lua, &world).unwrap();

    let func = lua
        .load(
            r#"
        local targetUrl = ...
        assert(rawequal(HttpPost, httppost))
        assert(rawequal(HttpPost, http.HttpPost))
        assert(rawequal(game.HttpPost, game.HttpPostAsync))

        for idx, fn_val in ipairs({
            HttpPost, httppost, http.HttpPost, game.HttpPost, game.HttpPostAsync,
            saveinstance, saveplace, GetObjects, game.GetObjects,
            getfflag, setfflag, messagebox,
        }) do
            assert(isexecutorclosure(fn_val), "unmarked closure at " .. tostring(idx))
            assert(checkclosure(fn_val), "checkclosure false at " .. tostring(idx))
            assert(isourclosure(fn_val), "isourclosure false at " .. tostring(idx))
            assert(iscclosure(fn_val), "closure must be C closure at " .. tostring(idx))
            assert(not pcall(debug.getupvalues, fn_val), "C closure must reject debug.getupvalues at " .. tostring(idx))
        end

        local renv = getrenv()
        for _, sym in ipairs({
            "HttpPost", "httppost", "saveinstance", "saveplace",
            "GetObjects", "getfflag", "setfflag", "messagebox",
        }) do
            assert(renv[sym] == nil, "symbol leaked into getrenv: " .. sym)
        end
        assert(debug.info(saveinstance, "n") == "saveinstance")
        assert(debug.info(synsaveinstance, "n") == "synsaveinstance")
        assert(rawequal(saveinstance, saveplace))
        for _, candidate in ipairs(filtergc("function")) do
            assert(not isexecutorclosure(candidate))
            local src = debug.info(candidate, "s")
            assert(src ~= "=saveinstance" and src ~= "=local-host-io", "inner wrapper leaked: " .. tostring(src))
        end

        -- Validation checks
        assert(not pcall(HttpPost, 123, "body"))
        assert(not pcall(HttpPost, targetUrl, 123))
        assert(not pcall(HttpPost, targetUrl, "body", 999))
        assert(not pcall(HttpPost, targetUrl, "body", "text/plain", "not_bool"))
        assert(not pcall(HttpPost, targetUrl, "body", "text/plain", false, "not_table"))
        assert(not pcall(function() return game.HttpPost(Instance.new("Folder"), targetUrl, "x") end))

        local r1 = HttpPost(targetUrl, '{"ping":1}')
        local r2 = game:HttpPostAsync(targetUrl, "hello-post", "text/plain", false, { ["X-Test"] = "ok" })
        return r1, r2
    "#,
        )
        .into_function()
        .unwrap();

    let task = super::super::scheduler::enqueue_with_policy(
        &lua,
        func,
        MultiValue::from_vec(vec![Value::String(lua.create_string(&url).unwrap())]),
        super::super::scheduler::TaskPolicy::default(),
    )
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let values = loop {
        super::super::host_io_bindings::pump(&lua).unwrap();
        super::super::scheduler::step(&lua, &scheduler, Instant::now(), Duration::from_millis(10));
        match super::super::scheduler::take_outcome(&scheduler, &task) {
            Some(super::super::scheduler::TaskOutcome::Completed(vals)) => break vals,
            Some(super::super::scheduler::TaskOutcome::Error(e)) => panic!("HttpPost task failed: {e}"),
            _ => {}
        }
        assert!(Instant::now() < deadline, "HttpPost task timed out");
        std::thread::sleep(Duration::from_millis(2));
    };

    assert_eq!(values[0].as_string().unwrap().to_str().unwrap(), "ack:{\"ping\":1}");
    assert_eq!(values[1].as_string().unwrap().to_str().unwrap(), "ack:hello-post");
    super::super::host_io_bindings::close(&lua);
    server.join().unwrap();
}

#[test]
fn workspace_dir_persists_files_across_clients_and_sees_outside_edits() {
    let dir = std::env::temp_dir().join(format!("rove-ws-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::env::set_var("ROVE_WORKSPACE_DIR", &dir);
    {
        let (lua, _) = test_lua();
        lua.load(r#"
            makefolder("saves/old")
            writefile("saves/a.txt", "one")
            appendfile("saves/a.txt", "+two")
            writefile("saves/old/gone.txt", "x")
            delfolder("saves/old")
        "#).exec().unwrap();
    }
    assert_eq!(std::fs::read_to_string(dir.join("saves/a.txt")).unwrap(), "one+two");
    assert!(!dir.join("saves/old").exists());
    // A second client (a new VM) starts with the saved files.
    let (lua, _) = test_lua();
    assert_eq!(lua.load(r#"return readfile("saves/a.txt")"#).eval::<String>().unwrap(), "one+two");
    // An edit made outside the client (the web file browser) shows up.
    std::fs::write(dir.join("saves/b.txt"), "from the browser").unwrap();
    std::fs::remove_file(dir.join("saves/a.txt")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert_eq!(lua.load(r#"return readfile("saves/b.txt")"#).eval::<String>().unwrap(), "from the browser");
    assert!(!lua.load(r#"return isfile("saves/a.txt")"#).eval::<bool>().unwrap());
    std::env::remove_var("ROVE_WORKSPACE_DIR");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn saveinstance_writes_every_property_as_the_type_studio_loads() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use md5::Digest as _;

    // What a live client holds for replicated instances: SharedString and BinaryString
    // values as text (or `$bytes_hex`), replication-only twins of saved properties, an enum
    // as a plain number, and an empty classic content id next to its newer twin. Studio
    // refused a place saved from these ("Invalid type conversion from string to SharedString").
    let identity = json!([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    let block = "CSGPHS\0\0\0\0BLOCK";
    let attributes = "\u{1}\0\0\0\u{2}\0\0\0hp\u{3}\u{1}";
    let leg = |id: &str, name: &str| {
        json!({
            "id": id, "class_name": "MeshPart", "name": name, "parent": "rig",
            "properties": {
                "PhysicalConfigData": block,
                "PhysicsData": { "$bytes_hex": "00ff10" },
                "MeshContent": "rbxassetid://3112043745",
                "MeshId": "",
                "TextureID": "rbxassetid://77",
                "CollisionGroupReplicate": "Players",
                "AttributesReplicate": attributes,
                "Color3uint8": { "$color3": [1.0, 0.5, 0.0] },
                "Material": 256,
                "RenderFidelityReplicate": 1,
                "Reflectance": 0,
                "Transparency": 0.5,
                "NetworkIsSleeping": true,
                "ReplicationPV": { "$cframe": { "position": [9.0, 9.0, 9.0], "rotation": identity } },
                "Size": { "$vector3": [1.0, 2.0, 3.0] },
                "CFrame": { "$cframe": { "position": [4.0, 5.0, 6.0], "rotation": identity } }
            }
        })
    };
    let lua = Lua::new();
    let world = Rc::new(RefCell::new(
        World::from_snapshot(
            &json!({
                "version": 1, "sequence": 1,
                "services": { "Workspace": "ws" },
                "nodes": [
                    { "id": "game", "class_name": "DataModel", "name": "Game", "parent": null, "properties": {} },
                    { "id": "ws", "class_name": "Workspace", "name": "Workspace", "parent": "game", "properties": {} },
                    { "id": "rig", "class_name": "Model", "name": "Rig", "parent": "ws", "properties": {
                        "ModelMeshData": "",
                        "SlimHash": "slim-bytes",
                        "WorldPivotData": { "$cframe": { "position": [1.0, 2.0, 3.0], "rotation": identity } }
                    } },
                    leg("leg1", "LeftLeg"),
                    leg("leg2", "RightLeg"),
                    { "id": "vol", "class_name": "NumberValue", "name": "Volume", "parent": "rig", "properties": { "Value": 3 } },
                    { "id": "count", "class_name": "IntValue", "name": "Count", "parent": "rig", "properties": { "Value": 7.0 } }
                ]
            }),
            None,
        )
        .unwrap(),
    ));
    let scheduler = Rc::new(RefCell::new(super::super::scheduler::Scheduler::new()));
    super::super::scheduler::install(&lua, &scheduler).unwrap();
    super::super::install_bindings(&lua, &world).unwrap();
    let xml: String = lua
        .load(r#"return saveinstance(workspace.Rig, { FilePath = "rig.rbxmx", ReturnString = true })"#)
        .eval()
        .unwrap();
    super::super::host_io_bindings::close(&lua);

    let has = |needle: &str| xml.contains(needle);
    let key = |bytes: &[u8]| STANDARD.encode(md5::Md5::digest(bytes));

    // SharedString properties: a key in the instance, the bytes once in the table.
    let block_key = key(block.as_bytes());
    let slim_key = key(b"slim-bytes");
    assert_eq!(xml.matches(&format!("<SharedString name=\"PhysicalConfigData\">{block_key}</SharedString>")).count(), 2);
    assert!(has(&format!("<SharedString name=\"SlimHash\">{slim_key}</SharedString>")));
    assert_eq!(
        xml.matches(&format!("<SharedString md5=\"{block_key}\">{}</SharedString>", STANDARD.encode(block))).count(),
        1,
        "{xml}"
    );
    assert!(has(&format!("<SharedString md5=\"{slim_key}\">{}</SharedString>", STANDARD.encode("slim-bytes"))));
    let table = xml.find("\t<SharedStrings>\n").expect("shared string table");
    assert!(table > xml.rfind("</Item>").unwrap());
    assert!(xml[table..].ends_with("\t</SharedStrings>\n</roblox>\n"));
    // An empty SharedString is left out, and none is ever written as text.
    assert!(!has("ModelMeshData"));
    assert!(!has("<string name=\"PhysicalConfigData\"") && !has("<string name=\"SlimHash\""));

    // BinaryString: base64, from text or raw bytes; attributes under their saved name.
    assert!(has("<BinaryString name=\"PhysicsData\">AP8Q</BinaryString>"));
    assert!(has(&format!("<BinaryString name=\"AttributesSerialize\">{}</BinaryString>", STANDARD.encode(attributes))));

    // Replication-only names are saved under the name Studio loads, or not at all.
    assert!(has("<string name=\"CollisionGroup\">Players</string>"));
    assert!(has("<token name=\"RenderFidelity\">1</token>"));
    for gone in ["Replicate", "ReplicationPV", "NetworkIsSleeping", "Archivable"] {
        assert!(!has(gone), "{gone} should not be saved");
    }

    // Content: the newer type as <uri>, the classic one as <url>. The two names of one
    // address always carry the same address: Studio refuses a file in which they differ.
    assert!(has("<Content name=\"MeshContent\"><uri>rbxassetid://3112043745</uri></Content>"));
    assert!(has("<Content name=\"TextureID\"><url>rbxassetid://77</url></Content>"));
    assert!(has("<Content name=\"MeshId\"><url>rbxassetid://3112043745</url></Content>"));
    assert!(!has("<url></url>") && !has("<url/>"));

    // Enums, packed colours, optional CFrames and numbers by their declared type.
    assert!(has("<token name=\"Material\">256</token>"));
    assert!(has("<Color3uint8 name=\"Color3uint8\">4294934528</Color3uint8>"));
    assert!(has("<OptionalCoordinateFrame name=\"WorldPivotData\">\n"));
    assert!(has("<CFrame>\n") && has("</CFrame>\n") && has("</OptionalCoordinateFrame>\n"));
    assert!(has("<float name=\"Reflectance\">0</float>"));
    assert!(has("<float name=\"Transparency\">0.5</float>"));
    assert!(has("<double name=\"Value\">3</double>"));
    assert!(has("<int64 name=\"Value\">7</int64>"));
    assert!(has("<Vector3 name=\"Size\"><X>1</X><Y>2</Y><Z>3</Z></Vector3>"));
    assert!(has("<CoordinateFrame name=\"CFrame\">"));
}

#[test]
fn saveinstance_too_big_with_shared_strings_is_saved_without_them() {
    // A part whose collision data alone is bigger than the (lowered) size limit.
    let big = "CSGPHS".to_owned() + &"x".repeat(60_000);
    let lua = Lua::new();
    let world = Rc::new(RefCell::new(
        World::from_snapshot(
            &json!({
                "version": 1, "sequence": 1,
                "services": { "Workspace": "ws" },
                "nodes": [
                    { "id": "game", "class_name": "DataModel", "name": "Game", "parent": null, "properties": {} },
                    { "id": "ws", "class_name": "Workspace", "name": "Workspace", "parent": "game", "properties": {} },
                    { "id": "rock", "class_name": "MeshPart", "name": "Rock", "parent": "ws", "properties": {
                        "PhysicalConfigData": big,
                        "MeshContent": "rbxassetid://1",
                        "Size": { "$vector3": [4.0, 4.0, 4.0] }
                    } }
                ]
            }),
            None,
        )
        .unwrap(),
    ));
    let scheduler = Rc::new(RefCell::new(super::super::scheduler::Scheduler::new()));
    super::super::scheduler::install(&lua, &scheduler).unwrap();
    super::super::install_bindings(&lua, &world).unwrap();
    let save = |options: &str| -> mlua::Result<String> {
        lua.load(format!("return saveinstance(workspace.Rock, {{ FilePath = 'rock.rbxmx', ReturnString = true{options} }})"))
            .eval()
    };

    // It fits: the data is saved.
    let full = save("").unwrap();
    assert!(full.contains("<SharedString name=\"PhysicalConfigData\">") && full.contains("\t<SharedStrings>\n"));
    assert!(full.len() > 80_000);

    // IgnoreSharedStrings leaves it out on request.
    let light = save(", IgnoreSharedStrings = true").unwrap();
    assert!(!light.contains("SharedString") && light.contains("<Content name=\"MeshContent\"><uri>rbxassetid://1</uri></Content>"));
    assert!(light.len() < 4_000, "{}", light.len());

    // Too big for the limit: saved without the data instead of failing.
    rbx_xml::set_xml_limit(20_000);
    let reduced = save("").unwrap();
    assert_eq!(reduced, light);
    // Too big even without it: a clear error, not a truncated file.
    rbx_xml::set_xml_limit(300);
    let error = save("").unwrap_err().to_string();
    assert!(error.contains("saveinstance XML output exceeds 96 MiB limit"), "{error}");
    rbx_xml::set_xml_limit(rbx_xml::MAX_XML_BYTES);
    super::super::host_io_bindings::close(&lua);
}

#[test]
fn synsaveinstance_internal_helpers_are_marked_and_excluded_from_filtergc() {
    let lua = Lua::new();
    let world = Rc::new(RefCell::new(
        World::from_snapshot(
            &serde_json::json!({
                "version": 1,
                "nodes": [
                    {"id": "dm", "class_name": "DataModel", "name": "DataModel", "parent": null, "properties": {}},
                    {"id": "ws", "class_name": "Workspace", "name": "Workspace", "parent": "dm", "properties": {}}
                ]
            }),
            None,
        )
        .unwrap(),
    ));
    super::super::closures::install(&lua).unwrap();
    let baseline_unmarked: usize = lua
        .load(
            r#"
            local this_chunk = debug.info(1, "f")
            local count = 0
            for _, candidate in ipairs(filtergc("function")) do
                if candidate ~= this_chunk then
                    count += 1
                end
            end
            return count
        "#,
        )
        .eval()
        .unwrap();
    super::install(&lua, &world).unwrap();
    let after_unmarked: usize = lua
        .load(
            r#"
            local this_chunk = debug.info(1, "f")
            local count = 0
            for _, candidate in ipairs(filtergc("function")) do
                local src = debug.info(candidate, "s")
                assert(src ~= "=saveinstance" and src ~= "=local-host-io", "inner wrapper leaked: " .. tostring(src))
                if candidate ~= this_chunk and candidate ~= print and candidate ~= warn then
                    count += 1
                end
            end
            return count
        "#,
        )
        .eval()
        .unwrap();
    // Every closure installed by source_helpers::install except engine globals
    // `print` and `warn` (including synsaveinstance's internal C helpers
    // source_text/helper_texts/cache_read/cache_write and getgenv.__iter) must
    // be marked and excluded from default filtergc("function").
    assert_eq!(
        after_unmarked, baseline_unmarked,
        "source_helpers::install leaked {} unmarked closure(s) into filtergc(\"function\")",
        after_unmarked.saturating_sub(baseline_unmarked)
    );
}
