local H = require("helpers")

describe(":Loom tasks", function()
  local daemon, client, review, ci, ship, said
  local notify, ui_select, ui_open = vim.notify, vim.ui.select, vim.ui.open

  local function lines(buf)
    return vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  end

  local function call(method, params)
    local result, err = client.call(method, params)
    H.eq(nil, err, method)
    return result
  end

  local function filled(buf, n)
    H.wait("the list to show " .. n .. " lines", function()
      return #lines(buf) == n
    end)
  end

  local function keys(k)
    vim.api.nvim_feedkeys(vim.keycode(k), "x", false)
  end

  before_each(function()
    H.reset()
    said = {}
    vim.notify = function(msg)
      table.insert(said, msg)
    end
    daemon = H.loomd()
    vim.g.loom_socket = daemon.socket
    client = require("loom.client")
    review = call("task.add", {
      title = "Review the cart",
      category = "review",
      repo = "acme/shop",
    })
    ci = call("task.add", { title = "Fix CI" })
    call("task.claim", { id = ci.id, by = "claude-1@/wt" })
    call("task.add", { title = "Already done", status = "done" })
    ship = call("task.add", {
      title = "Ship it",
      category = "chore",
      repo = "acme/shop",
      priority = "urgent",
    })
  end)

  after_each(function()
    vim.notify, vim.ui.select, vim.ui.open = notify, ui_select, ui_open
    vim.cmd("silent! tabonly")
    H.reset()
    daemon.kill()
  end)

  it("groups open and doing tasks by repo, most urgent first, then oldest", function()
    vim.cmd("Loom tasks")
    local buf = vim.api.nvim_get_current_buf()
    filled(buf, 5)
    H.eq({
      "acme/shop",
      "! open   chore   Ship it",
      "  open   review  Review the cart",
      "(no repo)",
      "  doing  ?       Fix CI  [claude-1@/wt]",
    }, lines(buf))
  end)

  it("names a repo as its oldest task spells it", function()
    call("task.add", { title = "Older", repo = "Acme/Tools" })
    call("task.add", { title = "Urgent", repo = "acme/tools", priority = "urgent" })

    vim.cmd("Loom tasks")
    filled(0, 8)

    H.eq({
      "Acme/Tools",
      "! open   ?       Urgent",
      "  open   ?       Older",
    }, vim.list_slice(lines(0), 4, 6))
  end)

  it("folds each repo under its header", function()
    vim.cmd("Loom tasks")
    filled(0, 5)
    H.eq(-1, vim.fn.foldclosed(2))
    vim.api.nvim_win_set_cursor(0, { 1, 0 })
    keys("<CR>")
    H.eq({ 1, 3 }, { vim.fn.foldclosed(2), vim.fn.foldclosedend(2) })
    H.eq(-1, vim.fn.foldclosed(5))
  end)

  it("opens the task file on <CR>", function()
    vim.cmd("Loom tasks")
    filled(0, 5)
    vim.api.nvim_win_set_cursor(0, { 5, 0 })
    keys("<CR>")
    H.eq(ci.file, vim.api.nvim_buf_get_name(0))
  end)

  it("updates when a task is added or changed", function()
    vim.cmd("Loom tasks")
    local buf = vim.api.nvim_get_current_buf()
    filled(buf, 5)
    call("task.set", { id = review.id, status = "done" })
    filled(buf, 4)
    call("task.add", { title = "New", repo = "acme/shop" })
    H.wait("the new task to appear", function()
      return lines(buf)[3] == "  open   ?      New"
    end)
  end)

  it("shows only the tasks that need triage on gn, and all again on a second gn", function()
    vim.cmd("Loom tasks")
    filled(0, 5)
    keys("gn")
    filled(0, 2)
    H.eq({ "(no repo)", "  doing  ?  Fix CI  [claude-1@/wt]" }, lines(0))
    H.eq({ "loom tasks: needs triage only" }, said)
    keys("gn")
    filled(0, 5)
  end)

  it("shows done and dropped tasks too on ga", function()
    call("task.add", { title = "Given up", status = "dropped" })
    vim.cmd("Loom tasks")
    filled(0, 5)
    keys("ga")
    filled(0, 7)
    H.eq({
      "  done     -       Already done",
      "  dropped  -       Given up",
    }, vim.list_slice(lines(0), 6, 7))
    keys("ga")
    filled(0, 5)
  end)

  it("shows only the repo under the cursor on gr", function()
    vim.cmd("Loom tasks")
    filled(0, 5)
    vim.api.nvim_win_set_cursor(0, { 3, 0 })
    keys("gr")
    filled(0, 3)
    H.eq("acme/shop", lines(0)[1])
    keys("gr")
    filled(0, 5)
    vim.api.nvim_win_set_cursor(0, { 4, 0 })
    keys("gr")
    filled(0, 2)
    H.eq("(no repo)", lines(0)[1])
  end)

  it("lists its keys on g?", function()
    vim.cmd("Loom tasks")
    filled(0, 5)
    keys("g?")
    for _, key in ipairs({ "<CR>", "gn", "ga", "gr", "g?" }) do
      assert(("\n" .. said[1]):find("\n" .. key .. "  ", 1, true),
        key .. " is missing from:\n" .. said[1])
    end
  end)

  local function status(task)
    return call("task.get", { id = task.id }).status
  end

  it("drops the task under the cursor on dd and finishes it on x", function()
    vim.cmd("Loom tasks")
    filled(0, 5)
    vim.api.nvim_win_set_cursor(0, { 2, 0 })
    keys("dd")
    filled(0, 4)
    H.eq("dropped", status(ship))
    vim.api.nvim_win_set_cursor(0, { 2, 0 })
    keys("x")
    filled(0, 2)
    H.eq("done", status(review))
  end)

  it("takes a count and a visual range for dd and x, skipping headers", function()
    vim.cmd("Loom tasks")
    filled(0, 5)
    vim.api.nvim_win_set_cursor(0, { 2, 0 })
    keys("2x")
    filled(0, 2)
    H.eq({ "done", "done", "doing" }, { status(ship), status(review), status(ci) })
    keys("ggVGd")
    filled(0, 1)
    H.eq("dropped", status(ci))
    H.eq("n", vim.fn.mode())
  end)

  it("reopens what the last dd or x closed on u, one step at a time", function()
    vim.cmd("Loom tasks")
    filled(0, 5)
    vim.api.nvim_win_set_cursor(0, { 2, 0 })
    keys("2dd")
    filled(0, 2)
    vim.api.nvim_win_set_cursor(0, { 2, 0 })
    keys("x")
    filled(0, 1)
    keys("u")
    filled(0, 2)
    H.eq({ "dropped", "dropped", "open" }, { status(ship), status(review), status(ci) })
    keys("u")
    filled(0, 5)
    H.eq({ "open", "open" }, { status(ship), status(review) })
    keys("u")
    H.eq("loom: nothing to reopen", said[#said])
  end)

  it("leaves a task that loomd would not close out of what u reopens", function()
    vim.cmd("Loom tasks")
    filled(0, 5)
    vim.api.nvim_win_set_cursor(0, { 2, 0 })
    daemon.kill()
    keys("dd")
    H.wait("the failed drop to be reported", function()
      return #said == 1
    end)
    keys("u")
    H.eq("loom: nothing to reopen", said[#said])
  end)

  it("sets the priority picked on p", function()
    local prompt
    vim.ui.select = function(items, opts, on_choice)
      prompt = { items, opts.prompt }
      on_choice("low")
    end
    vim.cmd("Loom tasks")
    filled(0, 5)
    vim.api.nvim_win_set_cursor(0, { 2, 0 })
    keys("p")
    H.eq({ { "urgent", "high", "normal", "low" }, "Priority of Ship it" }, prompt)
    H.wait("the task to sink below the normal one", function()
      return lines(0)[3] == "- open   chore   Ship it"
    end)
    H.eq("low", call("task.get", { id = ship.id }).priority)
  end)

  it("opens the task's URL on gx, and says when it has none", function()
    call("task.set", { id = ship.id, url = "https://example.com/acme/shop/pull/1" })
    local opened
    vim.ui.open = function(url)
      opened = url
    end
    vim.cmd("Loom tasks")
    filled(0, 5)
    vim.api.nvim_win_set_cursor(0, { 2, 0 })
    keys("gx")
    H.eq("https://example.com/acme/shop/pull/1", opened)
    vim.api.nvim_win_set_cursor(0, { 3, 0 })
    keys("gx")
    H.eq("loom: this task has no URL", said[#said])
  end)

  describe("r on a task", function()
    local list, reply_buf

    local function replies()
      return call("task.get", { id = review.id }).replies
    end

    before_each(function()
      vim.cmd("Loom tasks")
      list = vim.api.nvim_get_current_buf()
      filled(list, 5)
      vim.api.nvim_win_set_cursor(0, { 3, 0 })
      keys("r")
      reply_buf = vim.api.nvim_get_current_buf()
    end)

    it("sends nothing when its buffer is written empty", function()
      assert(reply_buf ~= list, "r opened no buffer")
      vim.cmd.write()
      H.eq("loom: an empty reply is not sent", said[#said])
      H.eq({}, replies())
    end)

    it("sends what was written as a reply from person, then closes its buffer", function()
      vim.api.nvim_buf_set_lines(reply_buf, 0, -1, false, { "Looks fine.", "", "Merge it." })
      vim.cmd.write()
      H.wait("the reply to land", function()
        return #replies() == 1
      end)
      H.eq("person", replies()[1].author)
      H.eq("Looks fine.\n\nMerge it.", vim.trim(replies()[1].body))
      H.wait("the reply buffer to close", function()
        return not vim.api.nvim_buf_is_valid(reply_buf)
      end)
      H.eq(list, vim.api.nvim_get_current_buf())
    end)
  end)

  describe("gt on a task", function()
    local repo

    local function press_gt_on_ship()
      vim.cmd("Loom tasks")
      filled(0, 5)
      vim.api.nvim_win_set_cursor(0, { 2, 0 })
      keys("gt")
    end

    local function worktree_of_ship()
      return call("task.get", { id = ship.id }).worktree
    end

    before_each(function()
      repo = H.repo()
    end)

    it("opens the task's worktree in a tab of its own", function()
      call("task.set", { id = ship.id, worktree = repo })

      press_gt_on_ship()

      H.eq(2, vim.fn.tabpagenr())
      H.eq(repo, vim.fn.getcwd())
    end)

    it("leaves the other tabs' directory alone", function()
      call("task.set", { id = ship.id, worktree = repo })
      local cwd = vim.fn.getcwd()

      press_gt_on_ship()
      vim.cmd.tabclose()

      H.eq(cwd, vim.fn.getcwd())
    end)

    it("opens the worktree with setup's open when one is given", function()
      call("task.set", { id = ship.id, worktree = repo })
      local opened
      require("loom").setup({
        worktree = {
          open = function(path)
            opened = path
          end,
        },
      })

      press_gt_on_ship()

      H.eq(repo, opened)
      H.eq(1, vim.fn.tabpagenr("$"))
    end)

    it("says so when the task has no worktree and setup has no create", function()
      press_gt_on_ship()

      H.eq("loom: this task has no worktree, and setup has no worktree.create to make one",
        said[#said])
      H.eq(1, vim.fn.tabpagenr("$"))
    end)

    describe("with setup's create", function()
      local asked, created_for

      local function answer(choice)
        vim.ui.select = function(_, opts, on_choice)
          asked = opts.prompt
          on_choice(choice)
        end
      end

      before_each(function()
        asked, created_for = nil, {}
        require("loom").setup({
          worktree = {
            create = function(task, cb)
              table.insert(created_for, task.id)
              cb(repo)
            end,
          },
        })
      end)

      it("asks first, and creates nothing on a no", function()
        answer("No")

        press_gt_on_ship()

        H.eq("Create a worktree for Ship it?", asked)
        H.eq({}, created_for)
      end)

      it("on a yes, records the worktree create hands back and opens it", function()
        answer("Yes")

        press_gt_on_ship()

        H.eq({ ship.id }, created_for)
        H.wait("the worktree to be opened in a tab", function()
          return vim.fn.tabpagenr() == 2
        end)
        H.eq(repo, vim.fn.getcwd())
        H.eq(repo, worktree_of_ship())
      end)
    end)
  end)

  it("returns tasks from the Lua API, blocking or by callback", function()
    local loom = require("loom")
    local tasks, err = loom.tasks()
    H.eq(nil, err)
    H.eq({ review.id, ci.id, ship.id }, vim.tbl_map(function(t)
      return t.id
    end, tasks))
    local got
    loom.tasks({ status = "done" }, function(e, result)
      got = { e, result }
    end)
    H.wait("the callback", function()
      return got ~= nil
    end)
    H.eq(nil, got[1])
    H.eq({ "Already done" }, vim.tbl_map(function(t)
      return t.title
    end, got[2]))
  end)
end)
