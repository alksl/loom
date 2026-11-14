-- Runs the specs in this directory inside one headless nvim: `nvim --clean -l test/run.lua [name]`.
-- A spec file calls describe/it/before_each/after_each; a failing `it` errors.

local test_dir = vim.fs.dirname(vim.fs.abspath(arg[0]))
local plugin_dir = vim.fs.dirname(test_dir)
vim.opt.runtimepath:prepend(plugin_dir)
package.path = test_dir .. "/?.lua;" .. package.path
vim.cmd.runtime("plugin/loom.lua")

-- Nothing a spec does may reach the real socket, vault or git config.
vim.env.LOOM_SOCKET = nil
vim.env.LOOM_VAULT = nil
vim.env.LOOM_DB = nil
vim.env.XDG_RUNTIME_DIR = vim.fn.tempname()
vim.env.GIT_CONFIG_GLOBAL = "/dev/null"
vim.env.GIT_CONFIG_NOSYSTEM = "1"

local cases, befores, afters, prefix = {}, {}, {}, {}

function _G.describe(name, fn)
  table.insert(prefix, name)
  local outer_b, outer_a = befores, afters
  befores, afters = vim.list_extend({}, outer_b), vim.list_extend({}, outer_a)
  fn()
  befores, afters = outer_b, outer_a
  table.remove(prefix)
end

function _G.before_each(fn)
  table.insert(befores, fn)
end

function _G.after_each(fn)
  table.insert(afters, fn)
end

function _G.it(name, fn)
  table.insert(cases, {
    name = table.concat(vim.list_extend(vim.list_extend({}, prefix), { name }), " "),
    fn = fn,
    befores = befores,
    afters = afters,
  })
end

local files = vim.fn.glob(test_dir .. "/*_spec.lua", false, true)
local only = arg[1]
for _, file in ipairs(files) do
  if not only or file:find(only, 1, true) then
    dofile(file)
  end
end

local failed = 0
for _, case in ipairs(cases) do
  local ok, err = xpcall(function()
    for _, b in ipairs(case.befores) do
      b()
    end
    case.fn()
  end, debug.traceback)
  for _, a in ipairs(case.afters) do
    local a_ok, a_err = xpcall(a, debug.traceback)
    if ok and not a_ok then
      ok, err = false, a_err
    end
  end
  if ok then
    io.write("ok   ", case.name, "\n")
  else
    failed = failed + 1
    io.write("FAIL ", case.name, "\n", tostring(err), "\n")
  end
end
io.write(("\n%d passed, %d failed\n"):format(#cases - failed, failed))
os.exit(failed == 0 and #cases > 0 and 0 or 1)
