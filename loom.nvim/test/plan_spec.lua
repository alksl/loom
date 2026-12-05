local H = require("helpers")

describe(":Loom plan", function()
  local daemon, client, plan, contract, formats, owned

  local function lines(buf)
    return vim.api.nvim_buf_get_lines(buf or 0, 0, -1, false)
  end

  local function call(method, params)
    local result, err = client.call(method, params)
    H.eq(nil, err, method)
    return result
  end

  local function press(keys)
    vim.api.nvim_feedkeys(vim.keycode(keys), "x", false)
  end

  local function row_of(buf, text)
    for row, line in ipairs(lines(buf)) do
      if line:find(text, 1, true) then
        return row
      end
    end
  end

  local function rule(name)
    return "── " .. name .. " " .. ("─"):rep(80 - 4 - #name)
  end

  --- Shows plan `slug` and waits until its view has `text` on a line.
  local function show(slug, text)
    vim.cmd("Loom plan " .. slug)
    local buf = vim.api.nvim_get_current_buf()
    H.wait("the plan to show " .. text, function()
      return row_of(buf, text) ~= nil
    end)
    return buf
  end

  before_each(function()
    H.reset()
    daemon = H.loomd()
    vim.g.loom_socket = daemon.socket
    client = require("loom.client")
    require("loom.icons").setup(false)
    plan = call("plan.add", {
      slug = "cart",
      title = "Fix the cart",
      steps = {
        { title = "Contract" },
        { title = "Formats" },
      },
    })
    contract, formats = plan.tree[1], plan.tree[2]
    owned = call("plan.expand", {
      slug = "cart",
      parent = formats.id,
      steps = { { title = "Owned writes" } },
    }).tree[2].children[1]
    call("plan.start", { slug = "cart" })
    call("task.set", { id = contract.id, status = "done" })
    call("task.claim", { id = formats.id, by = "claude-1@/wt" })
    call("plan.add", { slug = "other", title = "Unrelated" })
  end)

  after_each(function()
    H.reset()
    daemon.kill()
  end)

  it("shows the header, progress, keys and step tree", function()
    local buf = show("cart", "Owned writes")

    H.eq({
      "Fix the cart",
      "in progress · revision 1",
      "[#######-------------]  1/3 done · 1 doing · 1 ready",
      "<CR> step · gf file · r reply · ]] [[ jump · g? keys",
      "",
      rule("Steps"),
      "  done   Contract",
      "  doing  Formats  claude-1",
      "    open   Owned writes  ready",
    }, lines(buf))
  end)

  it("opens the step's task buffer on <CR>", function()
    local buf = show("cart", "Owned writes")

    vim.api.nvim_win_set_cursor(0, { row_of(buf, "Owned writes"), 0 })
    press("<CR>")

    H.eq("loom://task/" .. owned.id, vim.api.nvim_buf_get_name(0))
  end)

  it("opens the plan file on gf", function()
    show("cart", "Owned writes")

    press("gf")

    H.eq(plan.file, vim.api.nvim_buf_get_name(0))
  end)

  it("jumps between steps on ]] and [[", function()
    local buf = show("cart", "Owned writes")
    vim.api.nvim_win_set_cursor(0, { 1, 0 })

    press("]]")
    local first = vim.fn.line(".")
    press("2]]")
    local third = vim.fn.line(".")
    press("[[")

    H.eq(row_of(buf, "Contract"), first)
    H.eq(row_of(buf, "Owned writes"), third)
    H.eq(row_of(buf, "Formats"), vim.fn.line("."))
  end)

  it("updates when its tasks change or the tree grows", function()
    local buf = show("cart", "Owned writes")

    call("task.set", { id = owned.id, status = "done" })
    H.wait("the step and progress to change", function()
      return lines(buf)[9] == "    done   Owned writes"
        and lines(buf)[3] == "[#############-------]  2/3 done · 1 doing"
    end)
    call("plan.set", { slug = "cart", title = "Mend the cart" })
    H.wait("the new title", function()
      return lines(buf)[1] == "Mend the cart"
    end)
  end)

  it("keeps the cursor on its step when a step is added above it", function()
    local buf = show("cart", "Owned writes")
    vim.api.nvim_win_set_cursor(0, { row_of(buf, "Owned writes"), 0 })

    call("plan.expand", {
      slug = "cart",
      parent = contract.id,
      steps = { { title = "Schema" } },
    })

    H.wait("the new step to appear", function()
      return row_of(buf, "Schema") ~= nil
    end)
    H.eq(row_of(buf, "Owned writes"), vim.fn.line("."))
  end)

  it("names a step's blockers, and marks it ready once they are done", function()
    local buf = show("cart", "Owned writes")

    call("plan.expand", {
      slug = "cart",
      steps = {
        {
          title = "Docs",
          blocked_by = { owned.id },
        },
      },
    })
    H.wait("the blocked step", function()
      return lines(buf)[10] == "  open   Docs  blocked by Owned writes"
    end)
    call("task.set", { id = owned.id, status = "done" })

    H.wait("the step to become ready", function()
      return lines(buf)[10] == "  open   Docs  ready"
    end)
  end)

  it("starts a proposed plan on s", function()
    local buf = show("other", "proposed")

    press("s")

    H.wait("the plan to start", function()
      return vim.startswith(lines(buf)[2], "in progress")
    end)
  end)

  it("completes the plan on C once it is completable", function()
    local buf = show("cart", "Owned writes")
    call("task.set", { id = formats.id, status = "done" })
    call("task.set", { id = owned.id, status = "done" })
    H.wait("the completable mark", function()
      return lines(buf)[3] == "[####################]  3/3 done · completable"
    end)

    press("C")

    H.wait("the plan to complete", function()
      return vim.startswith(lines(buf)[2], "completed")
    end)
  end)

  it("says why C does nothing while steps are open", function()
    show("cart", "Owned writes")
    local messages = {}
    local notify = vim.notify
    vim.notify = function(msg)
      table.insert(messages, msg)
    end

    press("C")

    vim.notify = notify
    H.eq({ "loom: cart is not completable: 1 open, 1 doing" }, messages)
    H.eq("in_progress", call("plan.get", { slug = "cart" }).status)
  end)

  it("replies to the plan on r, as the user, and lists the reply under Decisions", function()
    local buf = show("cart", "Owned writes")

    press("r")
    vim.api.nvim_buf_set_lines(0, 0, -1, false, { "Docs go last." })
    vim.cmd.write()

    H.wait("the reply to show", function()
      return row_of(buf, "Docs go last.") ~= nil
    end)
    local replies = call("plan.get", { slug = "cart" }).replies
    H.eq(vim.env.USER, replies[1].author)
    H.eq(rule("Decisions"), lines(buf)[row_of(buf, "Docs go last.") - 2])
  end)

  it("reports an unknown slug and opens nothing", function()
    local before = vim.api.nvim_get_current_buf()
    local messages = {}
    local notify = vim.notify
    vim.notify = function(msg)
      table.insert(messages, msg)
    end
    vim.cmd("Loom plan nope")
    vim.notify = notify
    H.eq(before, vim.api.nvim_get_current_buf())
    H.eq({ select(2, require("loom").plan("nope")).message }, messages)
    H.eq(-1, vim.fn.bufnr("loom://plan/nope"))
  end)

  it("completes subcommands and plan slugs", function()
    H.eq({ "plan", "plans", "tasks" }, vim.fn.getcompletion("Loom ", "cmdline"))
    H.eq({ "cart", "other" }, vim.fn.getcompletion("Loom plan ", "cmdline"))
    H.eq({ "other" }, vim.fn.getcompletion("Loom plan o", "cmdline"))
  end)
end)
