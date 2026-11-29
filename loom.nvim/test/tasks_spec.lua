local H = require("helpers")

describe("the rendered task list", function()
  local render, glyph

  local function task(fields)
    return vim.tbl_extend("force", {
      status = "open",
      priority = "normal",
    }, fields)
  end

  local shop = {
    task({
      title = "Fix the flaky checkout spec",
      repo = "acme/shop",
      category = "ci",
      key = "github:acme/shop#415",
      request = {
        by = "person",
        at = "2026-11-20T12:00:00Z",
        body = "",
      },
      research = true,
    }),
    task({
      title = "Apply the discount before tax",
      repo = "acme/shop",
      status = "doing",
      priority = "urgent",
      category = "review",
      key = "github:acme/shop#412",
      claimed_by = "claude-01M81Z30PBSVADDYCTFRS5RGYP@/src/shop-412",
    }),
  }

  local function texts(rows)
    return vim.tbl_map(function(row)
      return row.text
    end, rows)
  end

  local function groups_on(row)
    return vim.tbl_map(function(mark)
      return mark[3]
    end, row.highlights)
  end

  local function highlighted(row, n)
    local mark = row.highlights[n]
    return row.text:sub(mark[1] + 1, mark[2])
  end

  before_each(function()
    H.reset()
    render = require("loom.list_render")
    glyph = require("loom.icons").defaults
  end)

  it("heads each repo's tasks with its name and count, most urgent first", function()
    local rows = render.render(shop, { width = 80 })

    H.eq({
      glyph.repo .. " acme/shop (2)",
      ("  %s  %s  review  Apply the discount before tax  #412  %s claude-01…"):format(
        glyph.doing,
        glyph.urgent,
        glyph.claim
      ),
      ("  %s     ci      Fix the flaky checkout spec    #415                %s  %s"):format(
        glyph.open,
        glyph.request,
        glyph.research
      ),
    }, texts(rows))
  end)

  it("has the same columns in words when icons are off, with less room for titles", function()
    require("loom.icons").setup(false)

    local rows = render.render(shop, { width = 80 })

    H.eq({
      "acme/shop (2)",
      "  doing  urgent  review  Apply the discount …  #412  claude-01…",
      "  open           ci      Fix the flaky check…  #415              asked  research",
    }, texts(rows))
  end)

  it("uses a glyph that setup overrides, and the default for the rest", function()
    require("loom.icons").setup({ request = "?" })

    local rows = render.render(shop, { width = 80 })

    H.eq(true, vim.endswith(rows[3].text, "?  " .. glyph.research))
  end)

  it("lines up each column across repo groups", function()
    require("loom.icons").setup(false)

    local rows = render.render({
      task({
        title = "Tidy",
        repo = "acme/dotfiles",
      }),
      task({
        title = "Bump Ruby",
        repo = "acme/shop",
        category = "chore",
        upstream = "merged",
      }),
    }, { width = 80 })

    H.eq({
      "acme/dotfiles (1)",
      "          open  -      Tidy",
      "acme/shop (1)",
      "  merged  open  chore  Bump Ruby",
    }, texts(rows))
  end)

  it("gives a column that no task in the list fills no space", function()
    require("loom.icons").setup(false)

    local rows = render.render({ task({ title = "Bump Ruby", category = "chore" }) }, {
      width = 80,
    })

    H.eq({ "no repo (1)", "  open  chore  Bump Ruby" }, texts(rows))
  end)

  it("marks a task that needs triage, with the category guessed for it", function()
    require("loom.icons").setup(false)

    local rows = render.render({
      task({
        title = "Guessed",
        category = "review",
        needs_triage = true,
      }),
      task({
        title = "Unknown",
        needs_triage = true,
      }),
      task({
        title = "Closed",
        status = "done",
        needs_triage = true,
      }),
    }, { width = 80 })

    H.eq({
      "no repo (3)",
      "  open  ? review  Guessed",
      "  open  ?         Unknown",
      "  done  -         Closed",
    }, texts(rows))
  end)

  it("cuts a long title so the row fits the width, and keeps what follows it", function()
    local long = task({
      title = "Move the pricing rules out of the controller and into a service of their own",
      key = "github:acme/shop#9",
    })

    local rows = render.render({ long }, { width = 50 })

    H.eq(50, vim.api.nvim_strwidth(rows[2].text))
    H.eq(true, vim.endswith(rows[2].text, "…  #9"))
  end)

  it("cuts a title of wide characters by the columns they take", function()
    local wide = task({
      title = "価格ルールをコントローラから専用のサービスへ移す作業",
      key = "github:acme/shop#9",
    })

    local rows = render.render({ wide }, { width = 30 })

    H.eq(true, vim.api.nvim_strwidth(rows[2].text) <= 30)
    H.eq(true, rows[2].text:find("…%s+#9$") ~= nil)
  end)

  it("keeps the columns after a cut wide title in line with the next row's", function()
    local rows = render.render({
      task({
        title = "🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀",
        key = "github:acme/shop#1",
      }),
      task({
        title = "Ship",
        key = "github:acme/shop#2",
      }),
    }, { width = 30 })

    H.eq(
      vim.fn.strdisplaywidth(rows[2].text),
      vim.fn.strdisplaywidth(rows[3].text)
    )
  end)

  it("cuts a claim of wide characters to ten columns", function()
    require("loom.icons").setup(false)

    local rows = render.render({
      task({
        title = "Ship",
        claimed_by = "クロード太郎さんのセッション@/src/x",
      }),
    }, { width = 80 })

    H.eq("  open  -  Ship  クロード…", rows[2].text)
  end)

  describe("upstream state", function()
    local function with_states(states)
      local tasks = {}
      for i, state in ipairs(states) do
        table.insert(tasks, task({
          title = string.char(64 + i),
          key = "github:acme/shop#" .. i,
          upstream = state or nil,
        }))
      end
      return tasks
    end

    it("leads the row, as a word when icons are off", function()
      require("loom.icons").setup(false)

      local rows = render.render(with_states({ "open", "draft", "merged", "closed" }), {
        width = 80,
      })

      H.eq({
        "no repo (4)",
        "  open    open  -  A  #1",
        "  draft   open  -  B  #2",
        "  merged  open  -  C  #3",
        "  closed  open  -  D  #4",
      }, texts(rows))
    end)

    it("is the task buffer's glyph and highlight with icons on", function()
      local rows = render.render(with_states({ "merged" }), { width = 80 })

      H.eq(true, vim.startswith(rows[2].text, "  " .. glyph.upstream_merged .. "  "))
      H.eq("LoomUpstreamMerged", groups_on(rows[2])[1])
    end)

    it("shows a state it does not know as its word, unhighlighted", function()
      local rows = render.render(with_states({ "archived" }), { width = 80 })

      H.eq(true, vim.startswith(rows[2].text, "  archived  "))
      H.eq("LoomStatusOpen", groups_on(rows[2])[1])
    end)

    describe("in a row with every column, without icons, at 80 columns", function()
      local function crowded(fields)
        return task(vim.tbl_extend("force", {
          title = "Apply the discount before tax",
          status = "dropped",
          priority = "urgent",
          category = "review",
          needs_triage = false,
          key = "github:acme/shop#12345",
          upstream = "merged",
          claimed_by = "claude-01M81Z30PBSVADDYCTFRS5RGYP@/src/shop",
          request = {
            by = "person",
            at = "2026-11-20T12:00:00Z",
            body = "",
          },
          research = true,
        }, fields or {}))
      end

      local function widest(rows)
        local most = 0
        for _, row in ipairs(rows) do
          most = math.max(most, vim.api.nvim_strwidth(row.text))
        end
        return most
      end

      before_each(function()
        require("loom.icons").setup(false)
      end)

      it("fits the window", function()
        local rows = render.render({ crowded() }, { width = 80 })

        H.eq(true, widest(rows) <= 80)
        H.eq(true, rows[2].text:find("merged", 1, true) ~= nil)
      end)

      it("cuts a state word longer than the known ones before anything else", function()
        local rows = render.render({
          crowded(),
          crowded({ upstream = "weirdstate" }),
        }, { width = 80 })

        H.eq(true, widest(rows) <= 80)
        H.eq(true, rows[3].text:find("weird…", 1, true) ~= nil)
        H.eq(true, rows[2].text:find("merged", 1, true) ~= nil)
      end)

      it("then cuts the claim", function()
        local rows = render.render({
          crowded({ category = "a-long-category" }),
        }, { width = 80 })

        H.eq(true, widest(rows) <= 80)
        H.eq(nil, rows[2].text:find("claude-01…", 1, true))
      end)
    end)

    it("leaves a task with no state blank beside one that has a state", function()
      require("loom.icons").setup(false)

      local rows = render.render(with_states({ "merged", false }), { width = 80 })

      H.eq("          open  -  B  #2", rows[3].text)
    end)
  end)

  it("highlights the header's name as a heading and its count as meta", function()
    local rows = render.render(shop, { width = 80 })

    H.eq({ "LoomTitle", "LoomMeta" }, groups_on(rows[1]))
    H.eq("(2)", highlighted(rows[1], 2))
  end)

  it("highlights status, priority, key, claim and marks as the task buffer does", function()
    local rows = render.render(shop, { width = 80 })

    H.eq({
      "LoomStatusDoing",
      "LoomPriorityUrgent",
      "LoomMeta",
      "LoomMeta",
    }, groups_on(rows[2]))
    H.eq({
      "LoomStatusOpen",
      "LoomMeta",
      "LoomRequest",
      "LoomResearch",
    }, groups_on(rows[3]))
    H.eq(glyph.urgent, highlighted(rows[2], 2))
    H.eq("#412", highlighted(rows[2], 3))
  end)

  it("highlights the triage mark", function()
    local rows = render.render({ task({ title = "Unknown", needs_triage = true }) }, {
      width = 80,
    })

    H.eq({ "LoomStatusOpen", "LoomTriage" }, groups_on(rows[2]))
  end)
end)

describe(":Loom tasks", function()
  local daemon, client, review, ci, ship, said
  local notify, ui_select, ui_open, ui_input = vim.notify, vim.ui.select, vim.ui.open, vim.ui.input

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
    -- Rows in words, so an expectation reads as the row does; the rendering specs cover glyphs.
    require("loom").setup({ icons = false })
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
    vim.notify, vim.ui.select, vim.ui.open, vim.ui.input = notify, ui_select, ui_open, ui_input
    vim.cmd("silent! tabonly")
    H.reset()
    daemon.kill()
  end)

  it("groups open and doing tasks by repo, most urgent first, then oldest", function()
    vim.cmd("Loom tasks")
    local buf = vim.api.nvim_get_current_buf()
    filled(buf, 5)
    H.eq({
      "acme/shop (2)",
      "  open   urgent  chore   Ship it",
      "  open           review  Review the cart",
      "no repo (1)",
      "  doing          ?       Fix CI           claude-1",
    }, lines(buf))
  end)

  it("names a repo as its oldest task spells it", function()
    call("task.add", { title = "Older", repo = "Acme/Tools" })
    call("task.add", { title = "Urgent", repo = "acme/tools", priority = "urgent" })

    vim.cmd("Loom tasks")
    filled(0, 8)

    H.eq({
      "Acme/Tools (2)",
      "  open   urgent  ?       Urgent",
      "  open           ?       Older",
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

  it("opens the task's buffer on <CR>", function()
    vim.cmd("Loom tasks")
    filled(0, 5)
    vim.api.nvim_win_set_cursor(0, { 5, 0 })

    keys("<CR>")

    H.eq("loom://task/" .. ci.id, vim.api.nvim_buf_get_name(0))
  end)

  it("updates when a task is added or changed", function()
    vim.cmd("Loom tasks")
    local buf = vim.api.nvim_get_current_buf()
    filled(buf, 5)
    call("task.set", { id = review.id, status = "done" })
    filled(buf, 4)
    call("task.add", { title = "New", repo = "acme/shop" })
    H.wait("the new task to appear", function()
      return lines(buf)[3] == "  open           ?      New"
    end)
  end)

  it("shows only the tasks that need triage on gn, and all again on a second gn", function()
    vim.cmd("Loom tasks")
    filled(0, 5)
    keys("gn")
    filled(0, 2)
    H.eq({ "no repo (1)", "  doing  ?  Fix CI  claude-1" }, lines(0))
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
      "  done             -       Already done",
      "  dropped          -       Given up",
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
    H.eq("acme/shop (2)", lines(0)[1])
    keys("gr")
    filled(0, 5)
    vim.api.nvim_win_set_cursor(0, { 4, 0 })
    keys("gr")
    filled(0, 2)
    H.eq("no repo (1)", lines(0)[1])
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
      return lines(0)[3] == "  open   low  chore   Ship it"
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

  describe("a row's request and research marks", function()
    local function list_with_a_request_and_research()
      call("task.request", { id = review.id, by = "person" })
      call("task.research", { id = review.id, author = "scout", body = "Found it." })
      vim.cmd("Loom tasks")
      filled(0, 5)
    end

    it("end the row as text that / finds", function()
      list_with_a_request_and_research()

      H.eq("  open           review  Review the cart            asked  research", lines(0)[3])
      H.eq(3, vim.fn.search("research"))
    end)
  end)

  describe("c on a task", function()
    local offered

    local function pick(n)
      vim.ui.select = function(items, opts, on_choice)
        offered = { vim.tbl_map(opts.format_item, items), opts.prompt }
        on_choice(items[n])
      end
    end

    local function press_c_on_review()
      vim.cmd("Loom tasks")
      filled(0, 5)
      vim.api.nvim_win_set_cursor(0, { 3, 0 })
      keys("c")
    end

    before_each(function()
      offered = nil
    end)

    it("sets the category picked from categories.toml, as a person's", function()
      vim.fn.writefile({
        "[[category]]",
        'name = "review"',
        'description = "Someone asked for a review."',
        "[[category]]",
        'name = "chore"',
        'description = "Upkeep."',
      }, daemon.dir .. "/vault/categories.toml")
      pick(2)

      press_c_on_review()

      H.wait("the categories to be offered", function()
        return offered ~= nil
      end)
      H.eq({ "review  Someone asked for a review.", "chore   Upkeep." }, offered[1])
      H.eq("Category of Review the cart", offered[2])
      H.wait("the row to show the new category", function()
        return lines(0)[3] == "  open           chore  Review the cart"
      end)
      H.eq({ by = "person" }, call("task.get", { id = review.id }).triage)
    end)

    it("says so when categories.toml defines none", function()
      pick(1)

      press_c_on_review()

      H.wait("the notice", function()
        return said[#said] == "loom: categories.toml defines no categories"
      end)
      H.eq(nil, offered)
    end)
  end)

  describe("R on a task", function()
    local prompt

    local function answer(note)
      vim.ui.input = function(opts, on_confirm)
        prompt = opts.prompt
        on_confirm(note)
      end
    end

    local function press_R_on_review()
      vim.cmd("Loom tasks")
      filled(0, 5)
      vim.api.nvim_win_set_cursor(0, { 3, 0 })
      keys("R")
    end

    local function request()
      return call("task.get", { id = review.id }).request
    end

    it("asks for research as person, with the note typed", function()
      answer("why is it slow?")

      press_R_on_review()

      H.eq("Ask for research on Review the cart, with a note or none: ", prompt)
      H.wait("the request to land", function()
        return request() ~= nil
      end)
      H.eq({ "person", "why is it slow?" }, { request().by, request().body })
    end)

    it("asks without a note when none is typed", function()
      answer("")

      press_R_on_review()

      H.wait("the request to land", function()
        return request() ~= nil
      end)
      H.eq("", request().body)
    end)

    it("asks for nothing when the prompt is cancelled", function()
      answer(nil)

      press_R_on_review()

      H.eq(nil, request())
    end)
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
