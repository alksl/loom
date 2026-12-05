local H = require("helpers")

describe(":Loom plans", function()
  local daemon, client, other

  local function lines(buf)
    return vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  end

  -- Plans created in the same second tie on `created`, so specs find a plan's line by its slug.
  local function slugs(buf)
    local found = {}
    for _, line in ipairs(lines(buf)) do
      table.insert(found, line:match("^  (%S+)"))
    end
    return found
  end

  local function row_of(buf, slug)
    for row, line in ipairs(lines(buf)) do
      if line:match("^  (%S+)") == slug then
        return row
      end
    end
  end

  local function call(method, params)
    local result, err = client.call(method, params)
    H.eq(nil, err, method)
    return result
  end

  before_each(function()
    H.reset()
    daemon = H.loomd()
    vim.g.loom_socket = daemon.socket
    client = require("loom.client")
    local cart = call("plan.add", { slug = "cart", title = "Fix the cart",
      steps = { { title = "Contract" }, { title = "Formats" } } })
    call("plan.start", { slug = "cart" })
    call("task.claim", { id = cart.tree[1].id, by = "claude-1@/wt" })
    other = call("plan.add", { slug = "other", title = "Unrelated" })
    require("loom.icons").setup(false)
  end)

  after_each(function()
    H.reset()
    daemon.kill()
  end)

  local function show_list()
    vim.cmd("Loom plans")
    local buf = vim.api.nvim_get_current_buf()
    H.wait("the list to fill", function()
      return #lines(buf) == 4
    end)
    return buf
  end

  it("groups the plans by status, with progress and the doing and ready steps", function()
    local buf = show_list()

    H.eq({
      "in progress (1)",
      "  cart   Fix the cart  [----------]  0/2  1 doing · 1 ready",
      "proposed (1)",
      "  other  Unrelated     [----------]  0/0",
    }, lines(buf))
  end)

  it("opens the plan's view on <CR>", function()
    local buf = show_list()

    vim.api.nvim_win_set_cursor(0, { row_of(buf, "cart"), 0 })
    vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)

    H.eq("loom://plan/cart", vim.api.nvim_buf_get_name(0))
    H.wait("the plan view to fill", function()
      return vim.startswith(lines(0)[1], "Fix the cart")
    end)
  end)

  it("folds a status's plans on <CR> on its header", function()
    show_list()

    vim.api.nvim_win_set_cursor(0, { 1, 0 })
    vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)

    H.eq(1, vim.fn.foldclosed(2))
    H.eq(-1, vim.fn.foldclosed(4))
  end)

  it("starts the proposed plan under the cursor on s", function()
    local buf = show_list()

    vim.api.nvim_win_set_cursor(0, { row_of(buf, "other"), 0 })
    vim.api.nvim_feedkeys("s", "x", false)

    H.wait("the plan to move under in progress", function()
      return lines(buf)[1] == "in progress (2)"
    end)
    H.eq("in_progress", call("plan.get", { slug = "other" }).status)
  end)

  it("marks a plan completable once its last step is done", function()
    local buf = show_list()

    for _, task in ipairs(call("task.list", { plan = "cart" })) do
      call("task.set", { id = task.id, status = "done" })
    end

    H.wait("the completable mark", function()
      return lines(buf)[2] == "  cart   Fix the cart  [##########]  2/2  completable"
    end)
  end)

  it("updates when a plan is added, archived or deleted", function()
    local buf = show_list()
    call("plan.add", { slug = "docs", title = "Write docs" })
    H.wait("the new plan to appear", function()
      return vim.list_contains(slugs(buf), "docs")
    end)
    call("plan.start", { slug = "other" })
    call("plan.complete", { slug = "other" })
    call("plan.archive", { slug = "other", body = "Nothing to say.\n" })
    H.wait("the archived plan to go", function()
      return not vim.list_contains(slugs(buf), "other")
    end)
    os.remove(vim.fn.fnamemodify(other.file, ":h") .. "/docs.md")
    H.wait("the deleted plan to go", function()
      return vim.deep_equal({ "cart" }, slugs(buf))
    end)
  end)
end)
