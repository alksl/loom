local H = require("helpers")

describe("loom client", function()
  local daemon, repo

  before_each(function()
    H.reset()
    daemon = H.loomd()
    repo = H.repo()
    vim.fn.chdir(repo)
    vim.g.loom_socket = daemon.socket
  end)

  after_each(function()
    H.reset()
    daemon.kill()
  end)

  it("resolves the socket from vim.g.loom_socket, then LOOM_SOCKET, then XDG_RUNTIME_DIR",
    function()
      local client = require("loom.client")
      H.eq(daemon.socket, client.socket())
      vim.g.loom_socket = nil
      vim.env.LOOM_SOCKET = "/run/elsewhere.sock"
      H.eq("/run/elsewhere.sock", client.socket())
      vim.env.LOOM_SOCKET = nil
      H.eq(vim.env.XDG_RUNTIME_DIR .. "/loom/loomd.sock", client.socket())
    end)

  it("connects on first use, not on require or setup", function()
    local loom = require("loom")
    loom.setup({})
    vim.wait(100)
    H.eq(false, require("loom.client").connected(), "connected before first use")
    local entries, err = loom.list({})
    H.eq(nil, err)
    H.eq({}, entries)
    H.eq(true, require("loom.client").connected(), "connected after list")
  end)

  it("adds a note in the current worktree and lists it", function()
    local loom = require("loom")
    vim.fn.chdir(repo .. "/lib")
    local note, err = loom.note_add(H.range(3, 3), "Sums an empty cart to nil.\n")
    H.eq(nil, err)
    H.eq(repo, note.repo.worktree)
    H.eq("open", note.status)
    local entries = loom.list({ worktree = repo })
    H.eq(1, #entries)
    H.eq({ id = note.id, file = note.file, worktree = repo, path = "lib/cart.rb", start = 3,
      ["end"] = 3, state = "ok", status = "open" }, entries[1])
  end)

  it("hands events to on() and stops after the returned function runs", function()
    local loom = require("loom")
    local seen = {}
    local off = loom.on("note.added", function(params)
      table.insert(seen, params.id)
    end)
    local note = loom.note_add(H.range(3, 3), "First.\n")
    H.wait("note.added", function()
      return #seen == 1
    end)
    H.eq(note.id, seen[1])
    off()
    loom.note_add(H.range(3, 3), "Second.\n")
    vim.wait(200)
    H.eq(1, #seen, "an event after off()")
  end)

  it("reconnects after loomd restarts and still gets events", function()
    local loom = require("loom")
    local client = require("loom.client")
    local added = {}
    loom.on("note.added", function(params)
      table.insert(added, params.id)
    end)
    H.eq(nil, select(2, loom.list({})))
    daemon.kill()
    H.wait("the client to notice loomd went away", function()
      return not client.connected()
    end)
    daemon = H.loomd(daemon.dir)
    H.wait("the client to reconnect by itself", function()
      return client.connected()
    end, 5000)
    local note, err = loom.note_add(H.range(3, 3), "After the restart.\n")
    H.eq(nil, err)
    H.wait("note.added after the restart", function()
      return added[1] == note.id
    end)
  end)

  it("fails a request with an error when loomd is not running", function()
    daemon.kill()
    local entries, err = require("loom").list({})
    H.eq(nil, entries)
    H.eq("connect", err.code)
  end)

  it("opens the note file", function()
    local loom = require("loom")
    local note = loom.note_add(H.range(3, 3), "Open me.\n")
    loom.open(note.id)
    H.eq(note.file, vim.api.nvim_buf_get_name(0))
  end)

  it("reloads a buffer showing a note when loomd changes it", function()
    local loom = require("loom")
    local note = loom.note_add(H.range(3, 3), "Reply to me.\n")
    loom.open(note.id)
    local buf = vim.api.nvim_get_current_buf()
    local _, err = require("loom.client").call("note.reply",
      { id = note.id, author = "claude", body = "Staged a fixup." })
    H.eq(nil, err)
    H.wait("the buffer to reload with the reply", function()
      return table.concat(vim.api.nvim_buf_get_lines(buf, 0, -1, false), "\n")
        :find("Staged a fixup.", 1, true) ~= nil
    end)
  end)

  it("leaves the buffer of a deleted note alone", function()
    local loom = require("loom")
    local note = loom.note_add(H.range(3, 3), "Delete me.\n")
    loom.open(note.id)
    local buf = vim.api.nvim_get_current_buf()
    local before = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    local deleted
    vim.v.warningmsg = ""
    loom.on("note.changed", function(params)
      deleted = params.deleted
    end)
    require("loom.client").call("note.rm", { id = note.id })
    H.wait("note.changed for the delete", function()
      return deleted
    end)
    vim.wait(100)
    H.eq(true, vim.api.nvim_buf_is_loaded(buf))
    H.eq(before, vim.api.nvim_buf_get_lines(buf, 0, -1, false))
    H.eq("", vim.v.warningmsg, "a warning about the deleted file")
  end)
end)
