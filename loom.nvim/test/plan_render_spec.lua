local H = require("helpers")

local now = 1764864000 -- 2025-12-04T16:00:00Z

local function entry(fields)
  return vim.tbl_extend("force", {
    status = "in_progress",
    repos = {},
    progress = { open = 0, doing = 0, done = 0, dropped = 0 },
    completable = false,
  }, fields)
end

local function step(fields)
  return vim.tbl_extend("force", {
    status = "open",
    blocked_by = {},
    blocked = false,
    children = {},
  }, fields)
end

--- A started plan of four steps: one done, one claimed with a child blocked by the last, which is
--- ready.
local function cart(fields)
  return vim.tbl_extend("force", entry({
    slug = "cart",
    title = "Fix the cart",
    revision = 3,
    repos = { "acme/shop" },
    goal = "Totals are right with discounts",
    body = "Why the cart is wrong.\n",
    progress = { open = 2, doing = 1, done = 1, dropped = 0 },
    replies = {},
    tree = {
      step({ id = "A", title = "Contract", status = "done" }),
      step({
        id = "B",
        title = "Formats",
        status = "doing",
        claimed_by = "claude-01M90TA4VN0P1F4VFF0870R98Z@/src/shop-formats",
        children = {
          step({ id = "C", title = "Owned writes", blocked_by = { "D" }, blocked = true }),
        },
      }),
      step({ id = "D", title = "Docs" }),
    },
  }), fields or {})
end

--- A section's rule in a view 40 columns wide.
local function rule(name)
  return "── " .. name .. " " .. ("─"):rep(40 - 4 - #name)
end

local function texts(rows)
  return vim.tbl_map(function(row)
    return row.text
  end, rows)
end

describe("the rendered plan list", function()
  local render

  before_each(function()
    H.reset()
    render = require("loom.plan_render")
    require("loom.icons").setup(false)
  end)

  local plans = {
    entry({ slug = "other", title = "Unrelated", status = "proposed" }),
    entry({
      slug = "cart",
      title = "Fix the cart",
      repos = { "acme/shop" },
      progress = { open = 2, doing = 1, done = 1, dropped = 0 },
    }),
    entry({
      slug = "old",
      title = "Old work",
      status = "completed",
      repos = { "acme/shop", "acme/api" },
      progress = { open = 0, doing = 0, done = 2, dropped = 1 },
    }),
    entry({
      slug = "ship",
      title = "Ship it",
      progress = { open = 0, doing = 0, done = 1, dropped = 0 },
      completable = true,
    }),
  }

  it("groups the plans in progress, proposed and completed, in aligned columns", function()
    local rows = render.list(plans, { width = 100, ready = { cart = 1 } })

    H.eq({
      "in progress (2)",
      "  cart   Fix the cart  [###-------]  1/4  acme/shop            1 doing · 1 ready",
      "  ship   Ship it       [##########]  1/1                       completable",
      "proposed (1)",
      "  other  Unrelated     [----------]  0/0",
      "completed (1)",
      "  old    Old work      [##########]  2/2  acme/shop, acme/api",
    }, texts(rows))
  end)

  it("leads each row with the status glyph in its colour when icons are on", function()
    require("loom.icons").setup(true)
    local glyph = require("loom.icons").defaults

    local rows = render.list({ plans[2] }, { width = 100, ready = {} })

    H.eq(glyph.plan_in_progress .. " in progress (1)", rows[1].text)
    H.eq(true, vim.startswith(rows[2].text, "  " .. glyph.plan_in_progress .. "  cart  "))
    H.eq("LoomPlanInProgress", rows[2].highlights[1][3])
  end)

  it("cuts the title to fit the window", function()
    local rows = render.list({ plans[2] }, { width = 57, ready = {} })

    H.eq("  cart  Fix the c…  [###-------]  1/4  acme/shop  1 doing", rows[2].text)
  end)
end)

describe("the rendered plan", function()
  local render

  before_each(function()
    H.reset()
    render = require("loom.plan_render")
    require("loom.icons").setup(false)
  end)

  it("shows the header, overview and step tree", function()
    local view = render.plan(cart(), { width = 40, now = now })

    H.eq({
      "Fix the cart",
      "in progress · revision 3 · acme/shop",
      "goal  Totals are right with discounts",
      "[#####---------------]  1/4 done · 1 doing · 1 ready",
      "<CR> step · gf file · r reply · ]] [[ jump · g? keys",
      "",
      rule("Overview"),
      "Why the cart is wrong.",
      "",
      rule("Steps"),
      "  done   Contract",
      "  doing  Formats  claude-…70R98Z",
      "    open   Owned writes  blocked by Docs",
      "  open   Docs  ready",
    }, view.lines)
  end)

  it("maps each step's line to its step", function()
    local view = render.plan(cart(), { width = 40, now = now })

    H.eq({ [11] = "A", [12] = "B", [13] = "C", [14] = "D" }, vim.tbl_map(function(s)
      return s.id
    end, view.steps))
  end)

  it("names each step's repo when the plan spans several", function()
    local plan = cart({ repos = { "acme/shop", "acme/api" } })
    plan.tree[3].repo = "acme/api"

    local view = render.plan(plan, { width = 40, now = now })

    H.eq("  open   Docs  acme/api  ready", view.lines[14])
  end)

  it("names a blocker outside the tree from opts.blockers", function()
    local plan = cart()
    plan.tree[2].children[1].blocked_by = { "X", "D" }

    local view = render.plan(plan, {
      width = 40,
      now = now,
      blockers = { X = { title = "Elsewhere", status = "doing" } },
    })

    H.eq("    open   Owned writes  blocked by Elsewhere, Docs", view.lines[13])
  end)

  it("marks nothing ready before the plan starts, and offers s", function()
    local view = render.plan(cart({ status = "proposed" }), { width = 40, now = now })

    H.eq("proposed · revision 3 · acme/shop", view.lines[2])
    H.eq("[#####---------------]  1/4 done · 1 doing", view.lines[4])
    H.eq("<CR> step · gf file · s start · r reply · ]] [[ jump · g? keys", view.lines[5])
    H.eq("  open   Docs", view.lines[14])
  end)

  it("marks a completable plan and offers C", function()
    local plan = cart({
      progress = { open = 0, doing = 0, done = 1, dropped = 0 },
      completable = true,
      tree = { step({ id = "A", title = "Contract", status = "done" }) },
    })

    local view = render.plan(plan, { width = 40, now = now })

    H.eq("[####################]  1/1 done · completable", view.lines[4])
    H.eq("<CR> step · gf file · C complete · r reply · ]] [[ jump · g? keys", view.lines[5])
  end)

  it("lists the replies under Decisions", function()
    local plan = cart({
      replies = {
        {
          author = "anton",
          at = "2025-12-04T14:00:00Z",
          body = "Docs last.\nThen ship.",
        },
      },
    })

    local view = render.plan(plan, { width = 40, now = now })

    H.eq({
      "",
      rule("Decisions"),
      "anton · 2 hours ago",
      "  Docs last.",
      "  Then ship.",
    }, vim.list_slice(view.lines, 15))
  end)

  it("leaves out the goal and overview a plan does not have", function()
    local view = render.plan(cart({ goal = vim.NIL, body = "" }), { width = 40, now = now })

    H.eq("[#####---------------]  1/4 done · 1 doing · 1 ready", view.lines[3])
    H.eq(rule("Steps"), view.lines[6])
  end)

  it("highlights the overview as markdown", function()
    local view = render.plan(cart({ body = "# Why\n\nIt is **wrong**.\n" }), {
      width = 40,
      now = now,
    })

    local groups = {}
    for _, mark in ipairs(view.highlights) do
      if mark[1] == 7 then
        table.insert(groups, mark[4])
      end
    end
    H.eq("# Why", view.lines[8])
    H.eq(true, vim.list_contains(groups, "@markup.heading.1.markdown"))
  end)

  it("colours step status, readiness and blockers", function()
    local view = render.plan(cart(), { width = 40, now = now })

    local function groups_on(row)
      local found = {}
      for _, mark in ipairs(view.highlights) do
        if mark[1] == row - 1 then
          found[mark[4]] = view.lines[row]:sub(mark[2] + 1, mark[3])
        end
      end
      return found
    end
    H.eq("blocked by Docs", groups_on(13).LoomBlocked)
    H.eq("ready", groups_on(14).LoomReady)
    H.eq("doing", groups_on(12).LoomStatusDoing)
  end)
end)
