local H = require("helpers")

describe("a rendered task", function()
  local render

  local function rendered(fields, opts)
    local task = vim.tbl_extend("force", {
      id = "01JD2F8K6T3W9Q4N7B5X0C1M2P",
      title = "Fix CI",
      status = "open",
      priority = "normal",
      created = "2026-11-20T12:55:00Z",
      tags = {},
      replies = {},
      body = "",
      needs_triage = false,
    }, fields or {})
    return render.render(task, vim.tbl_extend("force", {
      width = 40,
      now = render.epoch("2026-11-20T13:00:00Z"),
    }, opts or {}))
  end

  --- The rule that heads the section `name`, 40 columns wide as `rendered` asks.
  local function rule(name)
    return "── " .. name .. " " .. ("─"):rep(40 - 4 - #name)
  end

  local function highlights_of(section, row)
    return vim.tbl_filter(function(mark)
      return mark[1] == row
    end, section.highlights)
  end

  local function group_of(mark)
    return mark[4]
  end

  local function groups_of(section, row)
    return vim.tbl_map(group_of, highlights_of(section, row))
  end

  before_each(function()
    H.reset()
    render = require("loom.task_render")
  end)

  describe("header", function()
    local github = {
      title = "Apply the discount before tax",
      status = "doing",
      priority = "high",
      source = "github",
      key = "github:acme/shop#412",
      url = "https://example.com/acme/shop/pull/412",
      upstream = "open",
      repo = "acme/shop",
      worktree = "/src/shop-412",
      needs_triage = true,
      tags = { "subscribed", "issue" },
      plan = "checkout",
      claimed_by = "claude-1@/src/shop-412",
      claimed_at = "2026-11-20T11:00:00Z",
      created = "2026-11-17T12:00:00Z",
      request = {
        by = "person",
        at = "2026-11-20T12:30:00Z",
        body = "research this",
      },
      research = {
        file = "/vault/research/01JD.md",
        text = "Found it.\n",
      },
    }

    local function head_of_github(width)
      return rendered(github, {
        width = width,
        updated = render.epoch("2026-11-20T11:00:00Z"),
      }).head
    end

    it("shows every field that is set, with an icon each, above a rule", function()
      local head = head_of_github(80)

      H.eq({
        "Apply the discount before tax",
        "\u{f02d} acme/shop#412",
        table.concat({
          "\u{f192} doing",
          "\u{f062} high",
          "\u{f059} needs triage",
          "\u{f09b} github \u{f407} open",
          "\u{f252} asked",
          "\u{f0c3} research",
        }, "   "),
        "\u{f007} claim     claude-1 · 2 hours ago",
        "\u{e0a0} worktree  /src/shop-412",
        "\u{f02c} tags      subscribed, issue",
        "\u{f0ca} plan      checkout",
        "\u{f017} created   3 days ago, updated 2 hours ago",
        ("─"):rep(80),
      }, head.lines)
    end)

    it("has the same layout in words when icons are off", function()
      require("loom.icons").setup(false)

      local head = head_of_github(80)

      H.eq({
        "Apply the discount before tax",
        "acme/shop#412",
        "doing · high · needs triage · github open · asked · research",
        "claim     claude-1 · 2 hours ago",
        "worktree  /src/shop-412",
        "tags      subscribed, issue",
        "plan      checkout",
        "created   3 days ago, updated 2 hours ago",
        ("─"):rep(80),
      }, head.lines)
    end)

    it("gives a field that is not set no space", function()
      local head = rendered().head

      H.eq({
        "Fix CI",
        "\u{f10c} open   \u{f068} normal",
        "\u{f017} created   5 minutes ago",
        ("─"):rep(40),
      }, head.lines)
    end)

    it("moves the state that does not fit the width to a line of its own", function()
      local head = head_of_github(40)

      H.eq("\u{f192} doing   \u{f062} high   \u{f059} needs triage", head.lines[3])
      H.eq("\u{f09b} github \u{f407} open   \u{f252} asked   \u{f0c3} research", head.lines[4])
    end)

    it("highlights the title, and the state by status, priority and kind", function()
      local head = head_of_github(80)

      H.eq({ "LoomTitle" }, groups_of(head, 0))
      H.eq({
        "LoomStatusDoing",
        "LoomPriorityHigh",
        "LoomTriage",
        "LoomUpstreamOpen",
        "LoomRequest",
        "LoomResearch",
      }, groups_of(head, 2))
      H.eq({ "LoomLabel" }, groups_of(head, 3))
    end)

    describe("upstream state", function()
      local function source_chip(upstream)
        local head = rendered({
          source = "github",
          upstream = upstream,
        }).head
        return head.lines[2]:match("github.*$")
      end

      it("shows each state of a pull request with its glyph", function()
        local glyph = require("loom.icons").defaults

        local shown = vim.tbl_map(source_chip, { "open", "draft", "merged", "closed" })

        H.eq({
          "github " .. glyph.upstream_open .. " open",
          "github " .. glyph.upstream_draft .. " draft",
          "github " .. glyph.upstream_merged .. " merged",
          "github " .. glyph.upstream_closed .. " closed",
        }, shown)
      end)

      it("highlights each state with a group of its own", function()
        local function group_of_state(upstream)
          local head = rendered({ source = "github", upstream = upstream }).head
          return groups_of(head, 1)[3]
        end

        local groups = vim.tbl_map(group_of_state, { "open", "draft", "merged", "closed" })

        H.eq({
          "LoomUpstreamOpen",
          "LoomUpstreamDraft",
          "LoomUpstreamMerged",
          "LoomUpstreamClosed",
        }, groups)
      end)

      it("colours each state as GitHub does, for a dark background and a light one", function()
        local function fg(group)
          return ("#%06x"):format(vim.api.nvim_get_hl(0, { name = group, link = false }).fg)
        end
        local states = { "Open", "Draft", "Merged", "Closed" }
        local function colours()
          return vim.tbl_map(function(state)
            return fg("LoomUpstream" .. state)
          end, states)
        end

        vim.o.background = "dark"
        local dark = colours()
        vim.o.background = "light"
        local light = colours()
        vim.o.background = "dark"

        H.eq({ "#3fb950", "#9198a1", "#ab7df8", "#f85149" }, dark)
        H.eq({ "#1a7f37", "#59636e", "#8250df", "#d1242f" }, light)
      end)

      it("shows a state it does not know as its word, unhighlighted", function()
        local head = rendered({ source = "github", upstream = "archived" }).head

        H.eq(true, vim.endswith(head.lines[2], " github archived"))
        H.eq(2, #groups_of(head, 1))
      end)

      it("shows the source alone when it gives no state", function()
        require("loom.icons").setup(false)

        local head = rendered({ source = "github" }).head

        H.eq("open · normal · github", head.lines[2])
      end)
    end)

    it("shows the category beside the triage mark when a guess needs confirming", function()
      require("loom.icons").setup(false)

      local head = rendered({ category = "review", needs_triage = true }).head

      H.eq("open · normal · review · needs triage", head.lines[2])
    end)

    it("shows no triage mark on a task that is closed", function()
      require("loom.icons").setup(false)

      local head = rendered({ status = "done", needs_triage = true }).head

      H.eq("done · normal", head.lines[2])
    end)

    it("shows the repo and the URL when the task has no key", function()
      require("loom.icons").setup(false)

      local head = rendered({ repo = "acme/shop", url = "https://example.com/1" }).head

      H.eq("acme/shop · https://example.com/1", head.lines[2])
    end)

    it("cuts a long session name in a claim short, so the line holds at 60 columns", function()
      require("loom.icons").setup(false)

      local head = rendered({
        claimed_by = "claude-01M81Z30PBSVADDYCTFRS5RGYP@/src/elsewhere",
      }).head

      H.eq("claim     claude-01M81Z30…@/src/elsewhere", head.lines[3])
    end)

    it("names a claim's worktree when it is not the task's", function()
      require("loom.icons").setup(false)

      local head = rendered({
        claimed_by = "claude-1@/src/elsewhere",
        claimed_at = "2026-11-20T12:00:00Z",
      }).head

      H.eq("claim     claude-1@/src/elsewhere · 1 hour ago", head.lines[3])
    end)
  end)

  it("has the body's lines, without the newline that ends it", function()
    local out = rendered({ body = "One.\n\nTwo.\n" })

    H.eq({ "One.", "", "Two." }, out.body)
  end)

  it("has one empty line for an empty body, so there is somewhere to write", function()
    local out = rendered({ body = "" })

    H.eq({ "" }, out.body)
  end)

  it("has nothing after the body without research, replies or a request", function()
    local out = rendered()

    H.eq({}, out.tail.lines)
  end)

  it("shows the research text under a rule as wide as asked", function()
    local out = rendered({
      research = {
        file = "/vault/research/01JD.md",
        text = "## Where it fails\n\nIn `Cart#total`.\n\n",
      },
    })

    H.eq({
      "",
      rule("Research"),
      "## Where it fails",
      "",
      "In `Cart#total`.",
    }, out.tail.lines)
    H.eq({ { 1, 0, #out.tail.lines[2], "LoomRule" } }, highlights_of(out.tail, 1))
  end)

  describe("with comments on the research", function()
    local research = {
      file = "/vault/research/01JD.md",
      text = "## Where it fails\n\nIn the cart.\nOnly on CI.\n",
    }

    local function comment(fields)
      return vim.tbl_extend("force", {
        id = "01JD2L",
        by = "person",
        at = "2026-11-20T12:58:00Z",
        body = "Which cart?\nThe empty one?",
        start = 3,
        ["end"] = 4,
        snippet = "In the cart.\nOnly on CI.\n",
        state = "ok",
      }, fields or {})
    end

    it("draws a pending comment as virtual lines under its last line", function()
      local out = rendered({ research = research, comments = { comment() } })

      H.eq({
        {
          row = 5,
          lines = {
            { { "\u{f252} person · 2 minutes ago · comment, pending", "LoomRequest" } },
            { { "  Which cart?", "LoomRequest" } },
            { { "  The empty one?", "LoomRequest" } },
          },
        },
      }, out.tail.virt)
      H.eq(6, #out.tail.lines)
    end)

    it("highlights the lines a comment is on", function()
      local out = rendered({ research = research, comments = { comment() } })

      H.eq({ "LoomRequest" }, groups_of(out.tail, 4))
      H.eq({ "LoomRequest" }, groups_of(out.tail, 5))
      H.eq({}, groups_of(out.tail, 2))
    end)

    it("lists a drifted comment under the Research rule, with the lines it quoted", function()
      local drifted = comment({ state = "drifted", body = "Which cart?" })

      local out = rendered({ research = research, comments = { drifted } })

      H.eq({
        {
          row = 1,
          lines = {
            { { "\u{f252} person · 2 minutes ago · comment, drifted", "LoomRequest" } },
            { { "  > In the cart.", "LoomRequest" } },
            { { "  > Only on CI.", "LoomRequest" } },
            { { "  Which cart?", "LoomRequest" } },
          },
        },
      }, out.tail.virt)
      H.eq({}, groups_of(out.tail, 4))
    end)
  end)

  describe("with replies and a pending request", function()
    local thread = {
      replies = {
        {
          author = "claude",
          at = "2026-11-19T12:00:00Z",
          body = "I can take this.\n\nOnce the plan starts.\n",
        },
        {
          author = "person",
          at = "2026-11-20T12:58:00Z",
          body = "Thanks.",
        },
      },
      request = {
        by = "person",
        at = "2026-11-20T12:30:00Z",
        body = "research this",
      },
    }

    it("shows them oldest first, each with author, time and kind, then its text", function()
      local out = rendered(thread)

      H.eq({
        "",
        rule("Thread"),
        "\u{f075} claude · 1 day ago · reply",
        "  I can take this.",
        "",
        "  Once the plan starts.",
        "\u{f252} person · 30 minutes ago · request, pending",
        "  research this",
        "\u{f075} person · 2 minutes ago · reply",
        "  Thanks.",
      }, out.tail.lines)
    end)

    it("highlights who and when, and a pending request as one", function()
      local out = rendered(thread)

      H.eq("LoomMeta", highlights_of(out.tail, 2)[1][4])
      H.eq("LoomRequest", highlights_of(out.tail, 6)[1][4])
      H.eq({}, highlights_of(out.tail, 3))
    end)

    it("shows them without glyphs when icons are off", function()
      require("loom.icons").setup(false)

      local out = rendered(thread)

      H.eq("claude · 1 day ago · reply", out.tail.lines[3])
      H.eq("person · 30 minutes ago · request, pending", out.tail.lines[7])
    end)
  end)

  it("shows a request with no text as its line alone, after the research", function()
    local out = rendered({
      research = {
        file = "/vault/research/01JD.md",
        text = "Found it.\n",
      },
      request = {
        by = "person",
        at = "2026-11-20T12:59:50Z",
        body = "",
      },
    })

    H.eq({
      "",
      rule("Research"),
      "Found it.",
      "",
      rule("Thread"),
      "\u{f252} person · just now · request, pending",
    }, out.tail.lines)
  end)
end)

describe("the task buffer", function()
  local daemon, client, ui, task_buffer, review, said
  local notify = vim.notify

  local function call(method, params)
    local result, err = client.call(method, params)
    H.eq(nil, err, method)
    return result
  end

  local function lines(buf)
    return vim.api.nvim_buf_get_lines(buf or 0, 0, -1, false)
  end

  local function body(buf)
    local first, last = task_buffer.body_range(buf or 0)
    return vim.api.nvim_buf_get_lines(buf or 0, first, last, false)
  end

  local function write_body(text)
    local first, last = task_buffer.body_range(0)
    vim.api.nvim_buf_set_lines(0, first, last, false, text)
  end

  local function shows(what, text)
    H.wait(what, function()
      return vim.tbl_contains(lines(), text)
    end)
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
    ui = require("loom.ui")
    task_buffer = require("loom.task")
    review = call("task.add", {
      title = "Review the cart",
      body = "Check the discount.\n\nThen the tax.\n",
      repo = "acme/shop",
    })
  end)

  after_each(function()
    vim.notify = notify
    H.reset()
    daemon.kill()
  end)

  it("shows a task in a markdown buffer named after it, written through loom", function()
    local buf = ui.task(review.id)

    H.eq(buf, vim.api.nvim_get_current_buf())
    H.eq("loom://task/" .. review.id, vim.api.nvim_buf_get_name(buf))
    H.eq({ "acwrite", "markdown" }, { vim.bo[buf].buftype, vim.bo[buf].filetype })
    H.eq("Review the cart", lines(buf)[1])
    H.eq({ "Check the discount.", "", "Then the tax." }, body(buf))
    H.eq(false, vim.bo[buf].modified)
  end)

  it("shows the same buffer when the task is opened again", function()
    local first = ui.task(review.id)
    vim.cmd.enew()

    local second = ui.task(review.id)

    H.eq(first, second)
    H.eq(first, vim.api.nvim_get_current_buf())
  end)

  it("reports an unknown task and opens nothing", function()
    local before = vim.api.nvim_get_current_buf()

    local buf = ui.task("01JD2F8K6T3W9Q4N7B5X0C1M2P")

    H.eq(nil, buf)
    H.eq(before, vim.api.nvim_get_current_buf())
    H.eq(1, #said)
  end)

  it("saves only the body on :w, and leaves the rest of the task as it was", function()
    ui.task(review.id)
    write_body({ "Check the tax.", "", "Nothing else." })

    vim.cmd.write()

    local saved = call("task.get", { id = review.id })
    H.eq("Check the tax.\n\nNothing else.\n", saved.body)
    H.eq({ "Review the cart", "acme/shop" }, { saved.title, saved.repo })
    H.eq(false, vim.bo.modified)
    H.eq({ "Check the tax.", "", "Nothing else." }, body())
  end)

  it("puts an edit outside the body back, with a notice", function()
    ui.task(review.id)

    vim.api.nvim_buf_set_lines(0, 0, 1, false, { "Hacked" })

    H.wait("the title to come back", function()
      return lines()[1] == "Review the cart"
    end)
    H.eq({ "loom: only the task's body can be edited here" }, said)
    H.eq({ "Check the discount.", "", "Then the tax." }, body())
    H.eq(false, vim.bo.modified)
  end)

  describe("on :edit!", function()
    before_each(function()
      ui.task(review.id)
      write_body({ "My draft." })
      vim.cmd("edit!")
    end)

    it("takes the task's text again, dropping what was written", function()
      H.eq("Review the cart", lines()[1])
      H.eq({ "Check the discount.", "", "Then the tax." }, body())
      H.eq(false, vim.bo.modified)
    end)

    it("still puts an edit outside the body back", function()
      vim.api.nvim_buf_set_lines(0, 0, 1, false, { "Hacked" })

      H.wait("the title to come back", function()
        return lines()[1] == "Review the cart"
      end)
      H.eq({ "loom: only the task's body can be edited here" }, said)
    end)
  end)

  it("puts everything back when everything is deleted", function()
    ui.task(review.id)
    local before = lines()

    vim.api.nvim_buf_set_lines(0, 0, -1, false, {})

    H.wait("the buffer to be as it was", function()
      return vim.deep_equal(before, lines())
    end)
    H.eq(false, vim.bo.modified)
  end)

  describe("when an edit joins the body with the line outside it", function()
    local text = { "Check the discount.", "", "Then the tax." }

    local function keys_at(row, keys)
      vim.api.nvim_win_set_cursor(0, { row, 0 })
      vim.api.nvim_feedkeys(vim.keycode(keys), "x", false)
    end

    local function first_body_line()
      return task_buffer.body_range(0) + 1
    end

    local function last_body_line()
      local _, last = task_buffer.body_range(0)
      return last
    end

    local function saved_body()
      vim.cmd.write()
      return call("task.get", { id = review.id }).body
    end

    local function restored(before)
      H.wait("the buffer to be as it was", function()
        return vim.deep_equal(before, lines())
      end)
      H.eq(text, body())
      H.eq({ "loom: only the task's body can be edited here" }, said)
    end

    before_each(function()
      call("task.reply", { id = review.id, author = "claude", body = "On it." })
      ui.task(review.id)
    end)

    it("saves the body alone after <BS> at its start", function()
      keys_at(first_body_line(), "i<BS><Esc>")

      H.eq("Check the discount.\n\nThen the tax.\n", saved_body())
    end)

    it("puts the rule back after <BS> at the body's start", function()
      local before = lines()

      keys_at(first_body_line(), "i<BS><Esc>")

      restored(before)
    end)

    it("saves the body alone after J on the rule above it", function()
      keys_at(first_body_line() - 1, "J")

      H.eq("Check the discount.\n\nThen the tax.\n", saved_body())
    end)

    it("puts the rule back after J on it", function()
      local before = lines()

      keys_at(first_body_line() - 1, "J")

      restored(before)
    end)

    it("saves the whole body after J on its last line", function()
      keys_at(last_body_line(), "J")

      H.eq("Check the discount.\n\nThen the tax.\n", saved_body())
    end)

    it("keeps the body and what follows it after J on its last line", function()
      local before = lines()

      keys_at(last_body_line(), "J")

      restored(before)
    end)

    it("saves the whole body after <Del> at its end", function()
      keys_at(last_body_line(), "A<Del><Esc>")

      H.eq("Check the discount.\n\nThen the tax.\n", saved_body())
    end)

    it("keeps the body and what follows it after <Del> at its end", function()
      local before = lines()

      keys_at(last_body_line(), "A<Del><Esc>")

      restored(before)
    end)
  end)

  it("leaves an empty line to write on when the body's only line is deleted", function()
    call("task.set", { id = review.id, body = "One line.\n" })
    ui.task(review.id)
    local before = lines()

    vim.api.nvim_win_set_cursor(0, { task_buffer.body_range(0) + 1, 0 })
    vim.api.nvim_feedkeys("dd", "x", false)

    H.wait("the empty line", function()
      return #lines() == #before
    end)
    H.eq({ "" }, body())
  end)

  describe("after undo and redo around a put-back", function()
    local rows = {
      title = function()
        return 1
      end,
      rule = function()
        return task_buffer.body_range(0)
      end,
      ["first body line"] = function()
        return task_buffer.body_range(0) + 1
      end,
      ["last body line"] = function()
        return select(2, task_buffer.body_range(0))
      end,
      ["Thread heading"] = function()
        return select(2, task_buffer.body_range(0)) + 2
      end,
    }

    local function type_at(where, keys, pause)
      vim.api.nvim_win_set_cursor(0, { rows[where](), 0 })
      for _, key in ipairs(keys) do
        -- Unmapped, so dd outside the body edits the text instead of dropping the task.
        vim.api.nvim_feedkeys(vim.keycode(key), "nx", false)
        vim.wait(pause)
      end
    end

    local function saved_body()
      vim.cmd.write()
      return call("task.get", { id = review.id }).body
    end

    --- One example per pace: every key at once, and with time for the put-back between keys.
    local function sends_the_body_alone(where, keys, body)
      for pace, pause in pairs({ ["typed at once"] = 0, ["typed slowly"] = 30 }) do
        local name = ("%s on the %s, %s"):format(table.concat(keys, " "), where, pace)
        it(name, function()
          local before = lines()

          type_at(where, keys, pause)

          H.eq(body, saved_body())
          H.wait("the buffer to be as it was", function()
            return vim.deep_equal(before, lines())
          end)
        end)
      end
    end

    it("undo passes a put-back and reaches the edit before it", function()
      ui.task(review.id)
      type_at("first body line", { "oA new line.<Esc>" }, 30)
      type_at("title", { "dd" }, 30)

      type_at("title", { "u", "u" }, 30)

      H.eq({ "Check the discount.", "", "Then the tax." }, body())
    end)

    describe("with a thread", function()
      local body = "Check the discount.\n\nThen the tax.\n"

      before_each(function()
        call("task.reply", { id = review.id, author = "claude", body = "On it." })
        ui.task(review.id)
      end)

      sends_the_body_alone("title", { "dd", "u" }, body)
      sends_the_body_alone("rule", { "dd", "u" }, body)
      sends_the_body_alone("Thread heading", { "dd", "u" }, body)
      sends_the_body_alone("rule", { "J", "u" }, body)
      sends_the_body_alone("rule", { "J", "u", "u" }, body)
      sends_the_body_alone("rule", { "J", "u", "<C-r>" }, body)
      sends_the_body_alone("first body line", { "i<BS><Esc>", "u", "u" }, body)
      sends_the_body_alone("last body line", { "J", "u" }, body)
      sends_the_body_alone("last body line", { "J", "u", "<C-r>" }, body)
    end)

    describe("with nothing after the body", function()
      local body = "Check the discount.\n\nThen the tax.\n"

      before_each(function()
        ui.task(review.id)
      end)

      sends_the_body_alone("title", { "dd", "u" }, body)
      sends_the_body_alone("rule", { "J", "u", "<C-r>" }, body)
    end)

    describe("with an empty body", function()
      before_each(function()
        call("task.set", { id = review.id, body = "" })
        ui.task(review.id)
      end)

      sends_the_body_alone("rule", { "J", "u", "<C-r>" }, "")
    end)
  end)

  describe("with research", function()
    local research

    before_each(function()
      research = call("task.research", {
        id = review.id,
        author = "scout",
        heading = "Where it fails",
        body = "In the empty cart.",
      }).research
    end)

    it("shows the research text below the body", function()
      ui.task(review.id)

      local first = vim.fn.index(lines(), "## Where it fails")
      H.eq(true, vim.startswith(lines()[first], "── Research "))
      H.eq(true, vim.tbl_contains(lines(), "In the empty cart."))
    end)

    it("opens the research file on ge", function()
      ui.task(review.id)

      vim.api.nvim_feedkeys("ge", "x", false)

      H.eq(vim.uv.fs_realpath(research.file), vim.uv.fs_realpath(vim.api.nvim_buf_get_name(0)))
    end)

    --- The text of every virtual line in the current buffer, each line's chunks joined.
    local function virtual_lines()
      local out = {}
      local marks = vim.api.nvim_buf_get_extmarks(0, -1, 0, -1, { details = true })
      for _, mark in ipairs(marks) do
        for _, line in ipairs(mark[4].virt_lines or {}) do
          local text = ""
          for _, chunk in ipairs(line) do
            text = text .. chunk[1]
          end
          table.insert(out, text)
        end
      end
      return out
    end

    local function select_lines(first, last)
      vim.api.nvim_win_set_cursor(0, { vim.fn.index(lines(), first) + 1, 0 })
      vim.api.nvim_feedkeys("V", "x", false)
      vim.api.nvim_win_set_cursor(0, { vim.fn.index(lines(), last) + 1, 0 })
    end

    it("sends a comment on the selected research lines on R in visual mode and :w", function()
      ui.task(review.id)
      select_lines("## Where it fails", "In the empty cart.")

      vim.api.nvim_feedkeys("R", "x", false)
      vim.api.nvim_buf_set_lines(0, 0, -1, false, { "Too vague." })
      vim.cmd.write()

      local stamp = vim.split(research.text, "\n")[3]
      local comments
      H.wait("the comment to be stored", function()
        comments = call("task.get", { id = review.id }).comments
        return comments[1] ~= nil
      end)
      H.eq("person", comments[1].by)
      H.eq("Too vague.", comments[1].body)
      H.eq({ 1, 5 }, { comments[1].start, comments[1]["end"] })
      H.eq("## Where it fails\n\n" .. stamp .. "\n\nIn the empty cart.\n", comments[1].snippet)
    end)

    it("warns and sends nothing when the selection leaves the research", function()
      ui.task(review.id)
      select_lines("Then the tax.", "## Where it fails")

      vim.api.nvim_feedkeys("R", "x", false)

      H.eq({ "loom: select lines of the research to comment on them" }, said)
      H.eq("loom://task/" .. review.id, vim.api.nvim_buf_get_name(0))
      H.eq({}, call("task.get", { id = review.id }).comments)
    end)

    it("shows a comment under its lines, and drops it once it is cleared", function()
      ui.task(review.id)
      local commented = call("task.comment", {
        id = review.id,
        by = "person",
        body = "Which cart?",
        start = 5,
        ["end"] = 5,
        snippet = "In the empty cart.\n",
      })

      H.wait("the comment", function()
        return vim.tbl_contains(virtual_lines(), "  Which cart?")
      end)
      call("task.comment_done", { id = review.id, comment = commented.comments[1].id })

      H.wait("the comment to go", function()
        return not vim.tbl_contains(virtual_lines(), "  Which cart?")
      end)
    end)
  end)

  it("says so on ge when the task has no research", function()
    ui.task(review.id)

    vim.api.nvim_feedkeys("ge", "x", false)

    H.eq({ "loom: this task has no research" }, said)
    H.eq("loom://task/" .. review.id, vim.api.nvim_buf_get_name(0))
  end)

  describe("when its task changes elsewhere", function()
    it("redraws all of it while it is unmodified", function()
      ui.task(review.id)

      call("task.set", { id = review.id, title = "Review the basket", body = "New text.\n" })

      shows("the new title", "Review the basket")
      H.eq({ "New text." }, body())
      H.eq(false, vim.bo.modified)
    end)

    it("redraws all but the body while it is modified", function()
      ui.task(review.id)
      write_body({ "My draft." })

      call("task.set", { id = review.id, title = "Review the basket", body = "New text.\n" })

      shows("the new title", "Review the basket")
      H.eq({ "My draft." }, body())
      H.eq(true, vim.bo.modified)
    end)

    it("shows a reply and a request as they arrive", function()
      ui.task(review.id)

      call("task.reply", { id = review.id, author = "claude", body = "On it." })
      call("task.request", { id = review.id, by = "person", body = "dig deeper" })

      shows("the request", "  dig deeper")
      H.eq(true, vim.tbl_contains(lines(), "  On it."))
    end)

    it("shows research as it is written", function()
      ui.task(review.id)

      call("task.research", { id = review.id, author = "scout", body = "Found it." })

      shows("the research", "Found it.")
    end)
  end)

  describe("under <localleader>", function()
    local ui_select, ui_input = vim.ui.select, vim.ui.input

    local function press(lhs)
      vim.api.nvim_feedkeys(vim.keycode("<localleader>" .. lhs), "x", false)
    end

    local function task()
      return call("task.get", { id = review.id })
    end

    before_each(function()
      ui.task(review.id)
    end)

    after_each(function()
      vim.ui.select, vim.ui.input = ui_select, ui_input
    end)

    local function unmapped(lhs)
      return vim.fn.maparg(vim.keycode("<localleader>" .. lhs), "n") == ""
    end

    it("has every key the list acts on a task with", function()
      local keys = { "dd", "x", "c", "p", "gt", "gx", "r", "R" }

      local missing = vim.tbl_filter(unmapped, keys)

      H.eq({}, missing)
    end)

    it("drops the task on dd", function()
      press("dd")

      H.eq("dropped", task().status)
    end)

    it("finishes the task on x", function()
      press("x")

      H.eq("done", task().status)
    end)

    it("asks for research on R, for the task as it is now", function()
      local prompt
      vim.ui.input = function(opts, on_confirm)
        prompt = opts.prompt
        on_confirm("why?")
      end
      call("task.set", { id = review.id, title = "Review the basket" })
      shows("the new title", "Review the basket")

      press("R")

      H.eq("Ask for research on Review the basket, with a note or none: ", prompt)
      H.eq("why?", task().request.body)
    end)
  end)

  describe("bare keys", function()
    local ui_select, ui_input, ui_open = vim.ui.select, vim.ui.input, vim.ui.open
    local asked, opened

    local function type_keys(keys)
      vim.api.nvim_feedkeys(vim.keycode(keys), "x", false)
    end

    local function on_title()
      vim.api.nvim_win_set_cursor(0, { 1, 0 })
    end

    --- Puts the cursor on the start of body line `n`.
    local function on_body_line(n)
      vim.api.nvim_win_set_cursor(0, { task_buffer.body_range(0) + n, 0 })
    end

    local function on_thread()
      vim.api.nvim_win_set_cursor(0, { vim.fn.search("^  On it", "n"), 2 })
    end

    local function status()
      return call("task.get", { id = review.id }).status
    end

    local function nothing_asked()
      H.eq({}, asked)
      H.eq("open", status())
      H.eq({}, said)
    end

    before_each(function()
      asked, opened = {}, {}
      vim.ui.select = function(items, opts)
        table.insert(asked, opts.prompt)
      end
      vim.ui.input = function(opts)
        table.insert(asked, opts.prompt)
      end
      vim.ui.open = function(url)
        table.insert(opened, url)
      end
      call("task.set", {
        id = review.id,
        url = "https://example.com/acme/shop/pull/1",
        body = "Check the discount.\n\nSee https://example.com/spec for the tax.\n",
      })
      call("task.reply", {
        id = review.id,
        author = "claude",
        body = "On it, https://example.com/ci",
      })
      ui.task(review.id)
    end)

    after_each(function()
      vim.ui.select, vim.ui.input, vim.ui.open = ui_select, ui_input, ui_open
    end)

    describe("gx", function()
      it("opens the task's URL from the body away from a URL", function()
        on_body_line(1)

        type_keys("gx")

        H.eq({ "https://example.com/acme/shop/pull/1" }, opened)
      end)

      it("opens the URL under the cursor in the thread", function()
        on_thread()
        vim.fn.search("example.com/ci")

        type_keys("gx")

        H.eq({ "https://example.com/ci" }, opened)
      end)
    end)

    it("opens the worktree on gt from the body", function()
      local repo = H.repo()
      call("task.set", { id = review.id, worktree = repo })
      H.wait("the worktree to be drawn", function()
        return table.concat(lines(), "\n"):find(vim.fs.basename(repo), 1, true) ~= nil
      end)
      local shown
      require("loom").setup({
        worktree = {
          open = function(path)
            shown = path
          end,
        },
      })
      on_body_line(1)

      type_keys("gt")

      H.eq(repo, shown)
    end)

    describe("outside the body", function()
      it("drop the task on dd", function()
        on_title()

        type_keys("dd")

        H.eq("dropped", status())
        H.eq("Review the cart", lines()[1])
      end)

      it("finish the task on x", function()
        on_thread()

        type_keys("x")

        H.eq("done", status())
      end)

      it("take no count with them to the next key", function()
        on_title()

        type_keys("3xj")

        H.eq(2, vim.api.nvim_win_get_cursor(0)[1])
      end)

      it("set the category on c", function()
        on_title()

        type_keys("c")

        H.wait("the categories to be asked for", function()
          return #asked > 0 or #said > 0
        end)
      end)

      it("set the priority on p", function()
        on_title()

        type_keys("p")

        H.eq({ "Priority of Review the cart" }, asked)
      end)

      it("open a reply on r", function()
        on_title()

        type_keys("r")

        H.eq("loom://reply/" .. review.id, vim.api.nvim_buf_get_name(0))
      end)

      it("ask for research on R", function()
        on_title()

        type_keys("R")

        H.eq({ "Ask for research on Review the cart, with a note or none: " }, asked)
      end)
    end)

    describe("in the body", function()
      it("delete a line on dd", function()
        on_body_line(1)

        type_keys("dd")

        H.eq({ "", "See https://example.com/spec for the tax." }, body())
        nothing_asked()
      end)

      it("delete a character on x, with a count and a repeat", function()
        on_body_line(1)

        type_keys("2x.")

        H.eq("k the discount.", body()[1])
        nothing_asked()
      end)

      it("change a word on c", function()
        on_body_line(1)

        type_keys("cwMind<Esc>")

        H.eq("Mind the discount.", body()[1])
        nothing_asked()
      end)

      it("put from a register on p", function()
        on_body_line(1)

        type_keys('"ayy"ap')

        H.eq({ "Check the discount.", "Check the discount." }, vim.list_slice(body(), 1, 2))
        nothing_asked()
      end)

      it("replace a character on r", function()
        on_body_line(1)

        type_keys("rW")

        H.eq("Wheck the discount.", body()[1])
        H.eq("loom://task/" .. review.id, vim.api.nvim_buf_get_name(0))
      end)

      it("replace text on R", function()
        on_body_line(1)

        type_keys("RWreck<Esc>")

        H.eq("Wreck the discount.", body()[1])
        nothing_asked()
      end)
    end)

    it("lists on g? what works where", function()
      type_keys("g?")

      local help = said[#said]
      for _, part in ipairs({ "Anywhere", "Outside the body", "<localleader>", "gx", "dd" }) do
        assert(help:find(part, 1, true), part .. " is missing from:\n" .. help)
      end
    end)
  end)

  it("returns a task with its research from the Lua API", function()
    local task, err = require("loom").task(review.id)

    H.eq(nil, err)
    H.eq({ "Review the cart", nil }, { task.title, task.research })
  end)
end)
