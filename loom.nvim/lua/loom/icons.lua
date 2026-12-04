-- One Nerd Font glyph per task or plan field and state, shared by the task and plan views.
-- `require("loom").setup { icons = … }` turns them off or replaces single ones.

local M = {}

M.defaults = {
  open = "\u{f10c}", -- nf-fa-circle_o
  doing = "\u{f192}", -- nf-fa-dot_circle_o
  done = "\u{f058}", -- nf-fa-check_circle
  dropped = "\u{f057}", -- nf-fa-times_circle
  urgent = "\u{f06a}", -- nf-fa-exclamation_circle
  high = "\u{f062}", -- nf-fa-arrow_up
  normal = "\u{f068}", -- nf-fa-minus
  low = "\u{f063}", -- nf-fa-arrow_down
  category = "\u{f02b}", -- nf-fa-tag
  triage = "\u{f059}", -- nf-fa-question_circle
  repo = "\u{f02d}", -- nf-fa-book
  url = "\u{f0c1}", -- nf-fa-link
  github = "\u{f09b}", -- nf-fa-github
  source = "\u{f1e6}", -- nf-fa-plug, for a source with no glyph of its own
  claim = "\u{f007}", -- nf-fa-user
  worktree = "\u{e0a0}", -- nf-pl-branch
  tags = "\u{f02c}", -- nf-fa-tags
  plan = "\u{f0ca}", -- nf-fa-list_ul
  created = "\u{f017}", -- nf-fa-clock_o
  request = "\u{f252}", -- nf-fa-hourglass_half
  research = "\u{f0c3}", -- nf-fa-flask
  reply = "\u{f075}", -- nf-fa-comment
  upstream_open = "\u{f407}", -- nf-oct-git_pull_request
  upstream_draft = "\u{f040}", -- nf-fa-pencil
  upstream_merged = "\u{f419}", -- nf-oct-git_merge
  upstream_closed = "\u{f057}", -- nf-fa-times_circle
  plan_proposed = "\u{f0eb}", -- nf-fa-lightbulb_o
  plan_in_progress = "\u{f144}", -- nf-fa-play_circle
  plan_completed = "\u{f11e}", -- nf-fa-flag_checkered
  goal = "\u{f140}", -- nf-fa-bullseye
  ready = "\u{f04b}", -- nf-fa-play
  blocked = "\u{f023}", -- nf-fa-lock
  completable = "\u{f00c}", -- nf-fa-check
  bar_done = "\u{2588}", -- a full block; with icons off the bar is [##--]
  bar_todo = "\u{2591}", -- a light shade
}

local glyphs = M.defaults

--- `opts` is setup's `icons`: false for no icons, true for the defaults, or a table of the glyphs
--- to replace by name.
function M.setup(opts)
  glyphs = opts and vim.tbl_extend("force", M.defaults, opts == true and {} or opts) or {}
end

--- Whether icons are shown at all.
function M.enabled()
  return next(glyphs) ~= nil
end

--- The glyph called `name`, or nil when icons are off.
function M.get(name)
  return glyphs[name]
end

--- `glyph text` for the icon called `name`, or `text` alone when icons are off.
function M.with(name, text)
  local glyph = glyphs[name]
  return glyph and (glyph .. " " .. text) or text
end

return M
