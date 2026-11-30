return function()
  local json = tvi.json
  local module = "plugins.pi"
  local keys, launched, notices = {}, {}, {}
  local floating, overlay, escaped
  local left, spawn_error, rejected_write = 0, false, false

  local view = {
    leave_visual = function() left = left + 1; return true end,
    open_float = function(_, opts)
      assert(not floating)
      local handle = { opts = opts, header = opts.header }
      function handle:close()
        assert(floating == self)
        floating = nil
      end
      function handle:update(update) self.header = update.header end
      floating = handle
      return handle
    end,
  }
  _G.tvi = {
    json = json,
    keymap = { set = function(mode, key, callback) keys[mode .. key] = callback end },
    ui = {
      current_view = function() return view end,
      notify = function(text) notices[#notices + 1] = text end,
      open_overlay = function(opts)
        assert(not overlay and opts.anchor == "bottom_right")
        local handle = { title = opts.title, lines = opts.lines }
        function handle:update(update)
          self.title, self.lines = update.title, update.lines
        end
        function handle:close()
          assert(overlay == self)
          overlay = nil
        end
        overlay = handle
        return handle
      end,
    },
    process = { spawn = function(program, opts)
      assert(program == "node.exe")
      assert(table.concat(opts.args, "|") == "C:\\Program Files\\Pi\\cli.js|--mode|rpc|--no-session")
      assert(opts.cwd == "C:\\作業")
      if spawn_error then
        return nil, { kind = "not_found", message = "fixture missing" }
      end
      local child = { opts = opts, sent = {}, probes = {} }
      function child:write(line)
        if rejected_write then
          return false, "queue full"
        end
        assert(line:sub(-1) == "\n" and not line:sub(1, -2):find("\n", 1, true))
        assert(not self.terminated)
        local record = json.decode(line)
        if record.type == "get_state" then
          self.probes[#self.probes + 1] = record.id
        else
          assert(record.type == "prompt" and record.streamingBehavior == nil)
          self.sent[#self.sent + 1] = record
        end
        return true
      end
      function child:terminate() self.terminated = true end
      function child:stdout(...)
        local lines = {}
        for i = 1, select("#", ...) do
          lines[i] = json.encode(select(i, ...)) .. "\r\n"
        end
        self.opts.on_stdout(table.concat(lines))
      end
      function child:state(streaming, compacting, id)
        self:stdout({
          type = "response", command = "get_state", success = true,
          id = id or assert(self.probes[#self.probes]),
          data = { isStreaming = streaming, isCompacting = compacting or false },
        })
      end
      launched[#launched + 1] = child
      return child, nil
    end },
  }

  package.loaded[module] = nil
  local plugin = require(module).setup {
    key = "<F5>", resume_key = "<F6>", max_waiting = 4,
    program = "node.exe", args_prefix = { "C:\\Program Files\\Pi\\cli.js" }, cwd = "C:\\作業",
  }
  assert(not keys.visualgp and not keys.normalgP)
  local range = { start_line = 2, start_col = 3, end_line = 5, end_col = 7 }
  local path = "C:\\作業\\a b.md"
  local function open(file) keys["visual<F5>"](file or path, range) end
  local function key(name, text)
    local handle = assert(floating)
    if name == "Esc" then
      -- 本体がLuaに渡さずに閉じる。
      handle:close()
      escaped = true
    else
      handle.opts.on_key(handle, { name = name, text = text })
    end
  end
  local function text(value)
    open()
    key("text", value)
    key("Enter")
  end
  local function response(child, index, disposition, id)
    local reply = { type = "response", command = "prompt", id = id or child.sent[index].id }
    reply.success = disposition ~= false
    if reply.success then
      reply.data = { disposition = disposition }
    else
      reply.error = "prompt rejected"
    end
    return reply
  end
  local function is_waiting(i, value)
    assert(overlay.lines[i]:find(value, 1, true), overlay.lines[i])
  end

  open()
  key("Enter")
  key("Tab")
  key("text", " 　")
  key("A-Enter")
  key("Enter")
  assert(floating and left == 0 and #launched == 0)
  key("Esc")
  assert(escaped and not floating and left == 0)

  spawn_error = true
  open()
  key("text", "字")
  key("Enter")
  assert(floating.header:find("fixture missing", 1, true) and left == 0)
  spawn_error = false
  key("Backspace")
  key("Enter")
  assert(floating and #launched == 0)
  key("text", "字\"\\")
  key("A-Enter")
  key("text", "\u{2028}次")
  key("Enter")
  local child = assert(launched[1])
  assert(not floating and left == 1 and not overlay)
  assert(child.sent[1].type == "prompt")
  assert(child.sent[1].message == "file: C:\\作業\\a b.md\nrange: 2:3–5:7\ndesc: 字\"\\\n\u{2028}次")

  open("D:\\別\\doc.md")
  key("text", "second")
  key("Enter")
  text("third")
  text("fourth")
  text("fifth")
  text("sixth")
  assert(floating.header:find("満杯", 1, true) and left == 5 and #launched == 1)
  assert(#child.sent == 1 and #overlay.lines == 4 and overlay.lines[4] == "ほか1件")
  is_waiting(1, "D:\\別\\doc.md")
  is_waiting(2, "third")
  is_waiting(3, "fourth")
  key("Esc")

  -- An extension's run may settle while A's asynchronous input hooks are still running.
  local no_items = json.decode("[]")
  local failure = { role = "assistant", content = no_items, stopReason = "error" }
  child:stdout(response(child, 1, "handled", "unrelated"),
    { type = "message_end", message = failure },
    { type = "agent_settled", aborted = true }, response(child, 1, "started"),
    { type = "agent_start" }, { type = "message_end", message = failure },
    { type = "agent_end", messages = { failure }, willRetry = true })
  assert(#child.sent == 1 and #child.probes == 0 and #notices == 0)
  is_waiting(1, "D:\\別\\doc.md")

  -- An older settlement just after the response is also not evidence of idle.
  child:stdout({ type = "agent_settled", aborted = true })
  assert(#child.probes == 1 and #child.sent == 1)
  child:state(true)
  assert(#child.sent == 1 and #notices == 0)
  child:stdout({ type = "agent_start" }) -- retry
  local success = { role = "assistant", content = { { type = "text", text = "字" } }, stopReason = "stop" }
  local lines = json.encode({ type = "message_end", message = success })
    .. "\n" .. json.encode({ type = "agent_end", messages = { success }, willRetry = false })
    .. "\n" .. json.encode({ type = "agent_settled", aborted = false }) .. "\n"
  local split = assert(lines:find("字", 1, true))
  child.opts.on_stdout(lines:sub(1, split))
  assert(#child.sent == 1)
  child.opts.on_stdout(lines:sub(split + 1))
  assert(#child.sent == 1 and #child.probes == 2)
  child:state(false, false, child.probes[1])
  assert(#child.sent == 1)
  -- The A run is over; a separate manual compaction has begun since the probe.
  -- It emits compaction_end, not another agent_settled.
  child:stdout({ type = "compaction_start", reason = "manual" })
  child:state(false)
  assert(#child.sent == 1 and #child.probes == 3, "stale idle after compaction_start")
  child:state(false, true)
  is_waiting(1, "D:\\別\\doc.md")
  child:stdout({ type = "compaction_end", reason = "manual", aborted = false, willRetry = false })
  assert(#child.probes == 4 and #child.sent == 1, "compaction_end must recheck the gate")
  child:state(false)
  child:state(false) -- duplicate state reply must not send the next prompt twice
  assert(#child.sent == 2 and child.sent[2].message:find("second", 1, true))
  assert(#notices == 0)
  is_waiting(1, "third")

  -- A run can begin after an idle snapshot; a definitive preflight refusal
  -- is reported but never replayed automatically.
  local rejected = response(child, 2, false)
  rejected.error = "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message."
  child:stdout(rejected)
  assert(#child.sent == 2 and notices[#notices]:find("RPC拒否: Piが処理中", 1, true))
  child:state(true)
  is_waiting(1, "third")
  child:stdout({ type = "agent_settled" })
  child:state(false)
  assert(#child.sent == 3 and child.sent[3].message:find("third", 1, true))
  local aborted = { role = "assistant", content = no_items, stopReason = "aborted" }
  child:stdout(response(child, 3, "started"), response(child, 3, false), { type = "agent_start" },
    { type = "message_end", message = aborted }, { type = "agent_end", messages = { aborted }, willRetry = false },
    { type = "agent_settled", aborted = true })
  assert(#child.sent == 3)
  child:stdout({ type = "agent_start" }) -- independent run, not a retry of A
  child:state(true)
  child:state(true)
  assert(#child.sent == 3)
  child:stdout({ type = "message_end", message = success },
    { type = "agent_end", messages = { success }, willRetry = false },
    { type = "agent_settled", aborted = false })
  child:state(false)
  assert(#child.sent == 4 and notices[#notices]:find("中断", 1, true))

  -- handled has no own settlement, but independent work can still be running.
  child:stdout(response(child, 4, "handled"))
  assert(#child.sent == 4)
  child:state(true)
  is_waiting(1, "fifth")
  child:stdout({ type = "agent_settled" })
  local old_probe = #child.probes
  child:stdout({ type = "compaction_start" })
  child:state(false)
  assert(#child.probes == old_probe + 1 and #child.sent == 4)
  child:state(false, true)
  assert(#child.sent == 4)
  child:stdout({ type = "compaction_end" })
  child:state(false)
  assert(#child.sent == 5 and not overlay)
  child:stdout(response(child, 5, "queued"),
    { type = "message_end", message = failure },
    { type = "agent_end", messages = { failure }, willRetry = false },
    { type = "compaction_start", reason = "manual" },
    { type = "compaction_end", reason = "manual", aborted = false, willRetry = false, errorMessage = "fixture" },
    { type = "agent_settled", aborted = false })
  child:state(false)
  assert(notices[#notices]:find("モデル処理エラー", 1, true))
  assert(not plugin.resume())

  text("sent-before-exit")
  text("kept-for-resume")
  text("still-later")
  child.opts.on_exit({ code = 1, ok = false })
  assert(not child.terminated and #child.sent == 6)
  is_waiting(1, "kept-for-resume")
  is_waiting(2, "still-later")
  assert(overlay.title:find("停止中", 1, true))
  assert(notices[#notices]:find("再送しません", 1, true))
  text("not accepted while stopped")
  assert(floating and floating.header:find("停止中", 1, true))
  key("Esc")
  spawn_error = true
  assert(not plugin.resume() and #launched == 1 and #overlay.lines == 2)
  spawn_error = false
  assert(keys["normal<F6>"]())
  local next_child = assert(launched[2])
  assert(#next_child.sent == 1 and next_child.sent[1].message:find("kept-for-resume", 1, true))
  is_waiting(1, "still-later")
  child.opts.on_stdout("bad old record\n")
  child.opts.on_error({ kind = "stdin" })
  child.opts.on_exit({ code = 2 })
  assert(not next_child.terminated)
  next_child:stdout(response(next_child, 1, "handled"))
  rejected_write = true
  next_child:state(false)
  is_waiting(1, "still-later")
  assert(next_child.terminated and #next_child.sent == 1)
  rejected_write = false
  assert(not plugin.resume() and not plugin.resume() and #launched == 2)
  assert(notices[#notices]:find("終了待ち", 1, true))
  next_child:stdout({ type = "agent_settled" })
  next_child:state(false)
  assert(#next_child.sent == 1)
  next_child.opts.on_exit({ code = 1 })
  assert(#launched == 2)
  assert(plugin.resume())
  local last = assert(launched[3])
  assert(#last.sent == 1 and last.sent[1].message:find("still-later", 1, true) and not overlay)
  assert(not plugin.resume())
  next_child.opts.on_error({ kind = "stdin" })
  next_child.opts.on_exit({ code = 1 })
  assert(not last.terminated)
  last.opts.on_stdout("{not json}\n")
  assert(last.terminated and notices[#notices]:find("不正なRPCレコード", 1, true))
  assert(not plugin.resume())
  last.opts.on_exit({ code = 1 })
  assert(plugin.resume() and #launched == 3 and not overlay)

  text("dialog-request")
  local dialog = assert(launched[4])
  dialog:stdout({ type = "extension_ui_request", id = "notify", method = "notify" })
  assert(not dialog.terminated)
  dialog:stdout({ type = "extension_ui_request", id = "approval", method = "confirm" })
  assert(dialog.terminated and #dialog.sent == 1 and notices[#notices]:find("対話", 1, true))
  assert(not plugin.resume() and #launched == 4)
  dialog.opts.on_exit({ code = 1 })
  assert(plugin.resume() and #launched == 4)

  text("process-io-error")
  local io_child = assert(launched[5])
  text("waits-for-physical-exit")
  io_child.opts.on_error({ kind = "stdout" })
  assert(io_child.terminated and not plugin.resume() and #launched == 5)
  io_child:stdout(response(io_child, 1, "handled"), { type = "agent_settled" })
  assert(#io_child.probes == 0)
  io_child.opts.on_exit({ code = 1 })
  assert(#launched == 5 and plugin.resume())
  local resumed = assert(launched[6])
  assert(resumed.sent[1].message:find("waits-for-physical-exit", 1, true))

  -- get_state.isCompacting also covers work that need not emit compaction_end.
  -- Explicit recheck uses this child; neither busy results nor ordinary output spin.
  text("waiting-for-state-recheck")
  resumed:stdout(response(resumed, 1, "handled"))
  resumed:state(false, true)
  for _ = 1, 16 do
    resumed:stdout({ type = "queue_update", steering = no_items, followUp = no_items })
  end
  assert(#resumed.probes == 1 and #resumed.sent == 1)
  is_waiting(1, "waiting-for-state-recheck")
  assert(keys["normal<F6>"]() and not plugin.resume())
  assert(#resumed.probes == 2 and #launched == 6)
  resumed:state(false, true)
  assert(#resumed.probes == 2 and notices[#notices]:find("処理中", 1, true))
  assert(plugin.resume() and #resumed.probes == 3)
  resumed:state(false)
  resumed:state(false)
  assert(#resumed.sent == 2 and #launched == 6 and not overlay)
  assert(resumed.sent[2].message:find("waiting-for-state-recheck", 1, true))

  text("after-ordinary-rejection")
  resumed:stdout(response(resumed, 2, false))
  assert(notices[#notices]:find("(RPC拒否)", 1, true) and #resumed.sent == 2)
  resumed:state(false)
  assert(#resumed.sent == 3 and resumed.sent[3].message:find("after-ordinary-rejection", 1, true))

  -- Even if no terminal low-level event was observed, non-streaming during
  -- a compaction can confirm a post-acceptance settlement without opening the gate.
  text("after-early-settlement")
  resumed:stdout(response(resumed, 3, "started"), { type = "agent_settled", aborted = false },
    { type = "compaction_start", reason = "manual" })
  resumed:state(false, true)
  resumed:state(false, true)
  is_waiting(1, "after-early-settlement")
  resumed:stdout({ type = "compaction_end", reason = "manual", aborted = false, willRetry = false })
  resumed:state(false)
  assert(#resumed.sent == 4 and resumed.sent[4].message:find("after-early-settlement", 1, true))

  -- Exercise the default Windows launch via the visual mapping.
  local config, getenv, io_open = package.config, os.getenv, io.open
  local function launch_case(separator, program, first_error, cmd, launcher, expected, problem)
    local dir = [[C:\Program Files\Pi;managed]]
    package.config = separator .. "\n;\n?\n!\n-\n"
    os.getenv = function(name)
      assert(name == "PATH" and separator == "\\" and not program and first_error == "not_found")
      return [[.;relative;"]] .. dir .. [[";D:\other]]
    end
    io.open = function(path)
      assert(path:match("^%a:\\"), "relative PATH entry was searched")
      if (cmd and path == dir .. "\\pi.cmd") or (launcher and path == dir .. "\\pi-launcher.js") then
        return { close = function() end }
      end
    end
    local calls = {}
    tvi.process.spawn = function(name, opts)
      calls[#calls + 1] = name
      if #calls == 1 then
        assert(table.concat(opts.args, "|") == "--extra|--mode|rpc|--no-session")
        if first_error then return nil, { kind = first_error, message = "initial error" } end
      else
        assert(opts.cwd == "D:\\project")
        assert(table.concat(opts.args, "|") == dir .. "\\pi-launcher.js|--extra|--mode|rpc|--no-session")
      end
      return { write = function() return true end }
    end
    package.loaded[module] = nil
    require(module).setup { program = program, key = "<F5>", cwd = "D:\\project", args_prefix = { "--extra" } }
    text("fixture")
    assert(table.concat(calls, ",") == expected, table.concat(calls, ","))
    if problem then
      assert(floating and floating.header:find(problem, 1, true))
      key("Esc")
    else
      assert(not floating)
    end
  end
  launch_case("\\", nil, nil, true, true, "pi")
  launch_case("\\", nil, "not_found", true, true, "pi,node.exe")
  launch_case("\\", nil, "not_found", true, false, "pi", "pi-launcher.js")
  launch_case("\\", nil, "not_found", false, true, "pi", "initial error")
  launch_case("\\", nil, "spawn", true, true, "pi", "initial error")
  launch_case("\\", "pi", "not_found", true, true, "pi", "initial error")
  launch_case("/", nil, "not_found", true, true, "pi", "initial error")
  package.config, os.getenv, io.open = config, getenv, io_open
  package.loaded[module] = nil
end
