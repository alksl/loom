-- The connection to loomd: NDJSON JSON-RPC 2.0 over a unix socket (see PROTOCOL.md). It connects
-- on first use, subscribes to every worktree's events, and reconnects by itself once a live
-- connection drops.

local M = {}

M.timeout = 3000

local uv = vim.uv
local RETRY_MIN, RETRY_MAX = 100, 5000

local pipe ---@type uv.uv_pipe_t?
local state = "idle" -- idle | connecting | connected
local next_id = 0
local pending = {} -- id -> callback(err, result)
local queue = {} -- {id, line} written once connected
local partial = ""
local listeners = {} -- event -> {fn = true}
local retry_timer, retry_ms
local closed = false

function M.socket()
  if vim.g.loom_socket and vim.g.loom_socket ~= "" then
    return vim.g.loom_socket
  end
  if vim.env.LOOM_SOCKET and vim.env.LOOM_SOCKET ~= "" then
    return vim.env.LOOM_SOCKET
  end
  if vim.env.XDG_RUNTIME_DIR then
    return vim.env.XDG_RUNTIME_DIR .. "/loom/loomd.sock"
  end
end

function M.connected()
  return state == "connected"
end

local function fail_all(list, err)
  for id, cb in pairs(list) do
    list[id] = nil
    cb(err)
  end
end

local function dispatch(msg)
  if msg.id ~= nil then
    local cb = pending[msg.id]
    pending[msg.id] = nil
    if cb then
      cb(msg.error, msg.result)
    end
  elseif msg.method and listeners[msg.method] then
    for fn in pairs(listeners[msg.method]) do
      local ok, err = pcall(fn, msg.params)
      if not ok then
        vim.notify(("loom: %s handler: %s"):format(msg.method, err), vim.log.levels.ERROR)
      end
    end
  end
end

local connect

local function schedule_retry()
  if closed or retry_timer then
    return
  end
  retry_ms = math.min((retry_ms or RETRY_MIN / 2) * 2, RETRY_MAX)
  retry_timer = uv.new_timer()
  retry_timer:start(retry_ms, 0, function()
    retry_timer:close()
    retry_timer = nil
    vim.schedule(connect)
  end)
end

local function lost(err)
  if pipe and not pipe:is_closing() then
    pipe:close()
  end
  pipe, state, partial = nil, "idle", ""
  vim.schedule(function()
    fail_all(pending, err)
    schedule_retry()
  end)
end

local function on_read(err, data)
  if err or not data then
    lost({ code = "disconnected", message = "loom: lost the connection to loomd" })
    return
  end
  partial = partial .. data
  local msgs = {}
  while true do
    local nl = partial:find("\n", 1, true)
    if not nl then
      break
    end
    local line = partial:sub(1, nl - 1)
    partial = partial:sub(nl + 1)
    local ok, msg = pcall(vim.json.decode, line, { luanil = { object = true, array = true } })
    if ok and type(msg) == "table" then
      table.insert(msgs, msg)
    end
  end
  if #msgs > 0 then
    vim.schedule(function()
      for _, msg in ipairs(msgs) do
        dispatch(msg)
      end
    end)
  end
end

local function encode(id, method, params)
  if params == nil or vim.tbl_isempty(params) then
    params = vim.empty_dict()
  end
  return vim.json.encode({ jsonrpc = "2.0", id = id, method = method, params = params }) .. "\n"
end

local function send(method, params, cb)
  next_id = next_id + 1
  local id = next_id
  pending[id] = cb
  local line = encode(id, method, params)
  if state == "connected" then
    pipe:write(line)
  else
    table.insert(queue, line)
    connect()
  end
end

connect = function()
  if state ~= "idle" then
    return
  end
  local path = M.socket()
  closed = false
  state = "connecting"
  pipe = uv.new_pipe(false)
  pipe:connect(path or "", function(err)
    vim.schedule(function()
      if err then
        pipe:close()
        pipe, state, queue = nil, "idle", {}
        fail_all(pending, { code = "connect",
          message = ("loom: cannot connect to %s: %s"):format(path, err) })
        if retry_ms then
          schedule_retry()
        end
        return
      end
      state, retry_ms = "connected", RETRY_MIN / 2
      pipe:read_start(on_read)
      -- Subscribing first means no event can be missed between connecting and the first request.
      next_id = next_id + 1
      pipe:write(encode(next_id, "subscribe", {}))
      for _, line in ipairs(queue) do
        pipe:write(line)
      end
      queue = {}
    end)
  end)
end

--- Sends `method`. With `cb`, calls `cb(err, result)` later; without, waits and returns
--- `result, err`. `err` is loomd's `{code, message}`, or a string code: `connect`,
--- `disconnected` or `timeout`.
function M.call(method, params, cb)
  if cb then
    send(method, params, cb)
    return
  end
  local done, res, err = false, nil, nil
  send(method, params, function(e, r)
    done, err, res = true, e, r
  end)
  if not vim.wait(M.timeout, function()
    return done
  end, 5) then
    return nil, { code = "timeout", message = "loom: loomd did not answer " .. method }
  end
  return res, err
end

--- Calls `fn(params)` for each `event` loomd sends, and connects if nothing has yet. Returns a
--- function that stops it.
function M.on(event, fn)
  listeners[event] = listeners[event] or {}
  listeners[event][fn] = true
  connect()
  return function()
    listeners[event][fn] = nil
  end
end

--- Registers `fn` like `on`, without connecting.
function M.listen(event, fn)
  listeners[event] = listeners[event] or {}
  listeners[event][fn] = true
end

--- Drops the connection and stops reconnecting until the next call.
function M.close()
  closed = true
  if retry_timer then
    retry_timer:close()
    retry_timer = nil
  end
  retry_ms = nil
  if pipe and not pipe:is_closing() then
    pipe:close()
  end
  pipe, state, partial, queue = nil, "idle", "", {}
  fail_all(pending, { code = "disconnected", message = "loom: connection closed" })
end

return M
