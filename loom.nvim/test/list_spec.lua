local H = require("helpers")

describe(":Loom", function()
  local daemon, repo, first, second

  local function lines(buf)
    return vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  end

  local function virt_text(buf, row)
    local ns = vim.api.nvim_get_namespaces().loom_list
    local marks = vim.api.nvim_buf_get_extmarks(buf, ns, { row, 0 }, { row, -1 },
      { details = true })
    local text = {}
    for _, mark in ipairs(marks) do
      for _, chunk in ipairs(mark[4].virt_text or {}) do
        table.insert(text, chunk[1])
      end
    end
    return table.concat(text)
  end

  before_each(function()
    H.reset()
    daemon = H.loomd()
    repo = H.repo()
    vim.g.loom_socket = daemon.socket
    local loom = require("loom")
    -- A note in another worktree must stay out of this worktree's list.
    vim.fn.chdir(H.repo())
    loom.note_add(H.range(1, 1), "Elsewhere.\n")
    vim.fn.chdir(repo)
    first = loom.note_add(H.range(3, 3), "Sums an empty cart to nil.\nMore detail.\n")
    second = loom.note_add(H.range(4, 5), "Ends too early.\n")
    require("loom.client").call("note.reply",
      { id = first.id, author = "claude", body = "Staged a fixup." })
  end)

  after_each(function()
    H.reset()
    daemon.kill()
  end)

  it("lists the current worktree's notes, one per line", function()
    vim.cmd("Loom")
    local buf = vim.api.nvim_get_current_buf()
    H.wait("the list to fill", function()
      return #lines(buf) == 2
    end)
    H.eq({ "lib/cart.rb:3  Sums an empty cart to nil.", "lib/cart.rb:4-5  Ends too early." },
      lines(buf))
    H.eq("open  claude: Staged a fixup.", virt_text(buf, 0))
    H.eq("open", virt_text(buf, 1))
  end)

  it("opens the note file on <CR> and jumps to the anchor on gd", function()
    vim.cmd("Loom")
    local list = vim.api.nvim_get_current_buf()
    H.wait("the list to fill", function()
      return #lines(list) == 2
    end)
    vim.api.nvim_win_set_cursor(0, { 1, 0 })
    vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
    H.eq(first.file, vim.api.nvim_buf_get_name(0))

    vim.api.nvim_win_set_buf(0, list)
    vim.api.nvim_win_set_cursor(0, { 2, 0 })
    vim.api.nvim_feedkeys("gd", "x", false)
    H.eq(repo .. "/lib/cart.rb", vim.api.nvim_buf_get_name(0))
    H.eq(4, vim.api.nvim_win_get_cursor(0)[1])
  end)

  it("updates when a note is added, changed or deleted", function()
    vim.cmd("Loom")
    local buf = vim.api.nvim_get_current_buf()
    H.wait("the list to fill", function()
      return #lines(buf) == 2
    end)
    local client = require("loom.client")
    client.call("note.set_status", { id = second.id, status = "addressed" })
    H.wait("the status to change", function()
      return virt_text(buf, 1) == "addressed"
    end)
    client.call("note.rm", { id = first.id })
    H.wait("the deleted note to go", function()
      return #lines(buf) == 1
    end)
    require("loom").note_add(H.range(1, 1), "New.\n")
    H.wait("the new note to appear", function()
      return #lines(buf) == 2 and lines(buf)[2] == "lib/cart.rb:1  New."
    end)
  end)
end)
