local M = {}
local setup_done = false

local MAX_INPUT = 128 * 1024
local MAX_RECORD = 8 * 1024 * 1024
local DIALOG = { select = true, confirm = true, input = true, editor = true }
local BUSY = "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message."
local COMPACTING = "Cannot submit a prompt while compaction is in progress. Wait for compaction to finish and retry."

local function has_description(text)
  for _, cp in utf8.codes(text) do
    -- Unicode White_Space（タブ、改行、全角空白など）。
    if not ((cp >= 9 and cp <= 13) or cp == 32 or cp == 0x85 or cp == 0xa0
      or cp == 0x1680 or (cp >= 0x2000 and cp <= 0x200a) or cp == 0x2028
      or cp == 0x2029 or cp == 0x202f or cp == 0x205f or cp == 0x3000) then
      return true
    end
  end
  return false
end

local function readable(path)
  local file = io.open(path, "rb")
  if file then file:close() end
  return file ~= nil
end

local function spawn_pi(program, opts)
  local child, err = tvi.process.spawn(program or "pi", opts)
  if child or program ~= nil or package.config:sub(1, 1) ~= "\\" or err.kind ~= "not_found" then
    return child, err
  end

  -- シェルやカレントディレクトリを経由せず、PATH上の最初のpi.cmdと同じ場所だけを使う。
  local path = (os.getenv("PATH") or "") .. ";"
  local pos = 1
  while pos <= #path do
    local dir, next_pos = path:match('^"([^"]*)";()', pos)
    if not dir then dir, next_pos = path:match("^([^;]*);()", pos) end
    pos = next_pos
    if dir:match("^%a:[/\\]") or dir:match("^[/\\][/\\]") then
      local prefix = dir:gsub("[/\\]+$", "") .. "\\"
      if readable(prefix .. "pi.cmd") then
        local launcher = prefix .. "pi-launcher.js"
        if not readable(launcher) then
          return nil, { message = "この形式のpi.cmdは自動起動できません（同じ場所にpi-launcher.jsがありません）。programを指定してください" }
        end
        opts.args = { launcher, table.unpack(opts.args) }
        child, err = tvi.process.spawn("node.exe", opts)
        if not child then return nil, { message = "node.exe: " .. err.message } end
        return child
      end
    end
  end
  return nil, err
end

function M.setup(opts)
  assert(not setup_done, "Pi is already configured")
  opts = opts or {}
  local program = opts.program
  local cwd = opts.cwd
  local max_waiting = opts.max_waiting or 20
  assert(math.type(max_waiting) == "integer" and max_waiting >= 0, "max_waiting must be a nonnegative integer")
  local args = {}
  for i, arg in ipairs(opts.args_prefix or {}) do
    assert(type(arg) == "string", "args_prefix must contain strings")
    args[i] = arg
  end
  for _, arg in ipairs({ "--mode", "rpc", "--no-session" }) do
    args[#args + 1] = arg
  end

  local session, active, overlay
  local waiting, paused, blocked_overlay, next_id = {}, false, false, 0
  local pump

  local function notify(message)
    tvi.ui.notify("Pi: " .. message)
  end

  local function request_id()
    next_id = next_id + 1
    return ("tvi-%d"):format(next_id)
  end

  local function show_waiting()
    if #waiting == 0 then
      if overlay then
        overlay:close()
        overlay = nil
      end
      blocked_overlay = false
      return
    end
    local lines = {}
    for i = 1, math.min(#waiting, 3) do
      local item = waiting[i]
      lines[i] = item.path .. "  " .. item.range .. "  " .. item.desc
    end
    if #waiting > 3 then
      lines[#lines + 1] = ("ほか%d件"):format(#waiting - 3)
    end
    local title = paused and "Pi 待機 (停止中)" or "Pi 待機"
    if overlay then
      overlay:update({ title = title, lines = lines })
      return
    end
    local ok, handle = pcall(tvi.ui.open_overlay, {
      anchor = "bottom_right",
      title = title,
      lines = lines,
    })
    if ok then
      overlay, blocked_overlay = handle, false
    elseif not blocked_overlay then
      blocked_overlay = true
      notify("オーバーレイが使用中のため待機一覧を表示できません")
    end
  end

  local function pause(reason, stopping)
    local was_sent = active ~= nil
    active, paused = nil, true
    show_waiting()
    local uncertain = was_sent and "。送信済みの依頼は再送しません" or ""
    local recovery = stopping and "。終了後に明示的に再開してください" or "。明示的に再開してください"
    notify(reason .. uncertain .. recovery)
  end

  local function stop(link, reason)
    if session ~= link or link.stopping then
      return
    end
    -- terminate は終了の要求。回収通知が来るまで旧世代を手放さない。
    link.stopping = true
    link.child:terminate()
    pause(reason, true)
  end

  local function check_idle(link)
    link.ready = false
    if link.probe then
      link.probe_again = true
      return
    end
    local id = request_id()
    local ok, err = link.child:write(tvi.json.encode({ id = id, type = "get_state" }) .. "\n")
    if ok then
      link.probe = id
    else
      stop(link, "Piの状態を確認できません: " .. err)
    end
    return ok
  end

  local function complete(reason)
    active = nil
    if reason then
      notify("依頼失敗 (" .. reason .. ")")
    end
  end

  local function assistant_failure(message)
    if type(message) == "table" and message.role == "assistant" then
      if message.stopReason == "error" then
        return "モデル処理エラー"
      elseif message.stopReason == "aborted" then
        return "中断"
      end
      return false
    end
  end

  local function record(link, value)
    if value.type == "response" and value.command == "parse" and value.success == false then
      stop(link, "RPCレコードが拒否されました")
      return
    end
    if value.type == "extension_ui_request" and DIALOG[value.method] then
      -- 対話に決め打ちで回答せず、応答待ちのままにもさせない。
      stop(link, "Piの拡張機能がこのプラグインで扱えない対話を要求しました")
      return
    end
    if value.type == "response" and value.command == "get_state" and link.probe and value.id == link.probe then
      link.probe = nil
      local data = value.data
      if value.success ~= true or type(data) ~= "table" or type(data.isStreaming) ~= "boolean"
        or type(data.isCompacting) ~= "boolean" then
        stop(link, "Piの状態を確認できません")
      elseif link.probe_again then
        -- 応答待ちの間に状態が変わった。古い空き状態からは送信しない。
        link.probe_again = false
        check_idle(link)
      else
        -- 終端の低レベルイベントが未確認のsettledは、別runの遅延通知かもしれない。
        -- Aの完了確認と、圧縮などを含むセッション全体の空き判定は別。
        if active and active.candidate then
          if data.isStreaming then
            active.candidate = nil
          else
            complete(active.candidate.reason)
          end
        end
        local manual = link.manual_probe
        link.manual_probe = nil
        link.ready = not data.isStreaming and not data.isCompacting
        if link.ready then
          pump()
        elseif manual then
          notify("Piが処理中です。待機分は保持しました。処理後に再開操作で再確認できます")
        end
      end
      return
    end
    if active and value.type == "response" and value.id == active.id and value.command == "prompt" then
      if active.accepted then
        -- 受付済みの依頼は、以後の応答で「未受付」にはならない。
        return
      end
      if value.success == false then
        if value.error == BUSY or value.error == COMPACTING then
          -- Pi 1.7.0の受付前エラー。inputフックは通り得るので、この依頼は自動再送しない。
          complete("RPC拒否: Piが処理中です。必要なら指示を再入力してください")
        else
          complete("RPC拒否")
        end
        check_idle(link)
        return
      end
      local disposition = type(value.data) == "table" and value.data.disposition
      if value.success ~= true or (disposition ~= "handled" and disposition ~= "queued" and disposition ~= "started") then
        stop(link, "未対応のRPC応答")
      elseif disposition == "handled" then
        -- この依頼のrunはないが、拡張が別のrunを始めていることがある。
        complete()
        check_idle(link)
      else
        -- Pi 1.7.0はstarted応答をagent.promptより前に出力する。
        active.accepted = true
      end
      return
    end
    -- 状態応答が準備された後に起こった活動開始でも、古いidleを使わない。
    if value.type == "agent_start" or value.type == "compaction_start" then
      link.ready = false
      if link.probe then
        link.probe_again = true
      end
    end
    if not active then
      if not link.ready and (value.type == "agent_settled" or value.type == "compaction_end"
        or value.type == "summarization_retry_finished") then
        check_idle(link)
      end
      return
    elseif not active.accepted then
      -- runイベントに依頼IDはない。受付応答前のsettled/失敗は別runのもの。
      return
    end
    if value.type == "agent_start" then
      -- 再試行が始まれば途中の失敗は最終結果ではない。
      active.failure, active.ended, active.candidate = nil, nil, nil
    elseif value.type == "message_end" then
      local failure = assistant_failure(value.message)
      if failure ~= nil then
        active.failure = failure
      end
    elseif value.type == "agent_end" then
      active.ended = value.willRetry == false
      if type(value.messages) == "table" then
        for i = #value.messages, 1, -1 do
          local failure = assistant_failure(value.messages[i])
          if failure ~= nil then
            active.failure = failure
            break
          end
        end
      end
    elseif value.type == "auto_retry_end" and value.success == false then
      active.failure = "モデル処理エラー"
    elseif value.type == "compaction_end" then
      if (value.reason == "threshold" or value.reason == "overflow")
        and type(value.errorMessage) == "string" and value.willRetry ~= true then
        active.failure = "会話の圧縮エラー"
      end
      if active.candidate then
        check_idle(link)
      end
    elseif value.type == "summarization_retry_finished" and active.candidate then
      check_idle(link)
    elseif value.type == "agent_settled" then
      local reason = value.aborted == true and "中断" or active.failure
      if active.ended then
        -- agent_endだけでは完了にしない。settledに達した結果だけを確定し、
        -- 後続runや圧縮の状態は待機FIFOのゲートにだけ反映する。
        complete(reason)
      else
        active.candidate = { reason = reason }
      end
      check_idle(link)
    end
  end

  local function receive(link, bytes)
    if session ~= link or link.stopping then
      return
    end
    local first = 1
    while first <= #bytes do
      local lf = bytes:find("\n", first, true)
      local last = lf and lf - 1 or #bytes
      link.framed_len = link.framed_len + last - first + 1
      if link.framed_len > MAX_RECORD then
        stop(link, "RPCレコードが長すぎます")
        return
      end
      link.fragments[#link.fragments + 1] = bytes:sub(first, last)
      if not lf then
        return
      end
      local line = table.concat(link.fragments):gsub("\r$", "")
      link.fragments, link.framed_len = {}, 0
      local ok, value = pcall(tvi.json.decode, line)
      if not ok or type(value) ~= "table" or type(value.type) ~= "string" then
        stop(link, "不正なRPCレコード")
        return
      end
      record(link, value)
      if session ~= link or link.stopping then
        return
      end
      first = lf + 1
    end
  end

  local function start()
    local link = { fragments = {}, framed_len = 0, ready = true }
    local child, err = spawn_pi(program, {
      args = args,
      cwd = cwd,
      on_stdout = function(bytes) receive(link, bytes) end,
      on_error = function(error)
        stop(link, "プロセス入出力エラー (" .. error.kind .. ")")
      end,
      on_exit = function(result)
        if session ~= link then
          return
        end
        session = nil
        if link.stopping then
          notify("プロセスを停止しました。明示的に再開できます")
          return
        end
        local reason = "プロセスが終了しました"
        if result.code ~= nil then
          reason = reason .. (" (終了コード %d)"):format(result.code)
        end
        pause(reason, false)
      end,
    })
    if not child then
      return nil, "起動できません: " .. err.message
    end
    link.child = child
    session = link
    return link
  end

  local function send(item)
    local ok, err = session.child:write(item.line)
    if ok then
      active = item
    end
    return ok, err
  end

  pump = function()
    if paused or not session or not session.ready or active or #waiting == 0 then
      return
    end
    local ok, err = send(waiting[1])
    if not ok then
      stop(session, "送信キューに書き込めません: " .. err)
      return
    end
    table.remove(waiting, 1)
    show_waiting()
  end

  local function accept(path, range, desc)
    if paused then
      return false, "Piは停止中です。明示的に再開してください"
    end
    local defer = active or (session and not session.ready) or #waiting > 0
    if defer and #waiting >= max_waiting then
      return false, "Piの待機キューが満杯です"
    end
    local id = request_id()
    local message = ("file: %s\nrange: %s\ndesc: %s"):format(path, range, desc)
    local line = tvi.json.encode({ id = id, type = "prompt", message = message }) .. "\n"
    if #line > MAX_INPUT then
      return false, "送信内容が長すぎます"
    end
    local item = { id = id, line = line, path = path, range = range, desc = desc }
    if defer then
      waiting[#waiting + 1] = item
      show_waiting()
      return true
    end
    if not session then
      local link, err = start()
      if not link then
        return false, "Piを" .. err
      end
    end
    local ok, err = send(item)
    if not ok then
      stop(session, "送信キューに書き込めません: " .. err)
      return false, "送信できません: " .. err
    end
    return true
  end

  local function open(path, range)
    local view = tvi.ui.current_view()
    local span = ("%d:%d–%d:%d"):format(range.start_line, range.start_col, range.end_line, range.end_col)
    local desc = ""
    local function display(problem)
      -- 編集対象の改行やタブは入力欄の1行に見える形で示す。
      local shown = desc:gsub("\n", " ↵ "):gsub("\t", " ⇥ ")
      return { header = (problem and problem .. "  |  " or "") .. "> " .. shown }
    end
    local display_opts = display()
    display_opts.title = "Piへの指示"
    display_opts.on_key = function(float, key)
      if key.name == "Enter" then
        if not has_description(desc) then
          float:update(display("指示を入力してください"))
          return
        end
        local ok, err = accept(path, span, desc)
        if not ok then
          float:update(display(err))
          return
        end
        float:close()
        view:leave_visual()
        return
      elseif key.name == "Backspace" then
        local pos = utf8.offset(desc, -1)
        if pos then
          desc = desc:sub(1, pos - 1)
        end
      else
        local text = key.name == "Tab" and "\t" or (key.name == "A-Enter" and "\n" or key.text)
        if not text then
          return
        end
        if #desc + #text > MAX_INPUT then
          float:update(display("指示が長すぎます"))
          return
        end
        desc = desc .. text
      end
      float:update(display())
    end
    return view:open_float(display_opts)
  end

  local function resume()
    if not paused then
      if not session or active or #waiting == 0 or session.ready then
        return false
      end
      if session.probe then
        notify("Piの空き状態を確認中です")
        return false
      end
      -- 分岐要約など完了イベントを出さない処理に備え、同じ子で1回だけ照会。
      if not check_idle(session) then
        return false
      end
      session.manual_probe = true
      notify("同じ会話でPiの空き状態を確認しています")
      return true
    end
    if session then
      notify("旧プロセスの終了待ちです。終了後に再度再開してください")
      return false
    end
    if #waiting > 0 then
      local link, err = start()
      if not link then
        notify(err)
        return false
      end
    end
    paused = false
    show_waiting()
    pump()
    return not paused
  end

  tvi.keymap.set("visual", opts.key or "gp", open, { desc = "Piに指示を入力" })
  if opts.resume_key ~= false then
    tvi.keymap.set("normal", opts.resume_key or "gP", resume, { desc = "Piの待機依頼を再開" })
  end
  M.resume = resume
  setup_done = true
  return M
end

return M
