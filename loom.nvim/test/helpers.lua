-- A real loomd on a temp socket and vault, a temp git repo, and a clean plugin for every spec.

local H = {}

local repo_root = vim.fs.dirname(vim.fs.dirname(vim.fs.dirname(vim.fs.abspath(arg[0]))))
local loomd_bin = vim.env.LOOMD or (repo_root .. "/target/debug/loomd")

function H.eq(want, got, what)
  if not vim.deep_equal(want, got) then
    error(("%s\nwant: %s\n got: %s"):format(what or "not equal", vim.inspect(want),
      vim.inspect(got)), 2)
  end
end

function H.wait(what, cond, ms)
  if not vim.wait(ms or 3000, cond, 10) then
    error("timed out waiting for " .. what, 2)
  end
end

function H.run(cmd, cwd)
  local out = vim.system(cmd, { cwd = cwd, text = true }):wait()
  assert(out.code == 0, table.concat(cmd, " ") .. ": " .. out.stderr)
  return vim.trim(out.stdout)
end

--- Starts loomd on `dir`'s socket and vault; the same `dir` restarts it on the same files.
function H.loomd(dir)
  dir = dir or vim.fn.tempname()
  vim.fn.mkdir(dir .. "/vault", "p")
  local d = { dir = dir, socket = dir .. "/run/loomd.sock" }
  d.proc = vim.system({ loomd_bin, "--socket", d.socket, "--vault", dir .. "/vault", "--db",
    dir .. "/index.db" }, { text = true })
  H.wait("loomd to bind " .. d.socket, function()
    local pipe = vim.uv.new_pipe(false)
    local up
    pipe:connect(d.socket, function(err)
      up = not err
    end)
    vim.wait(200, function()
      return up ~= nil
    end, 5)
    pipe:close()
    return up
  end)
  function d.kill()
    d.proc:kill(9)
    d.proc:wait()
  end
  return d
end

--- A git repo with one commit of lib/cart.rb, returned with its path resolved.
function H.repo()
  local dir = vim.fn.tempname()
  vim.fn.mkdir(dir .. "/lib", "p")
  vim.fn.writefile({ "class Cart", "  def total", "    items.sum(&:price)", "  end", "end" },
    dir .. "/lib/cart.rb")
  H.run({ "git", "init", "-q", "-b", "main" }, dir)
  H.run({ "git", "add", "." }, dir)
  H.run({ "git", "-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-q",
    "-m", "Add cart" }, dir)
  return vim.uv.fs_realpath(dir)
end

function H.range(start, finish)
  return { type = "range", path = "lib/cart.rb", start = start, ["end"] = finish,
    snippet = "    items.sum(&:price)\n" }
end

--- Drops every loom module and buffer, so each spec starts from an unconnected plugin.
function H.reset()
  if package.loaded["loom.client"] then
    package.loaded["loom.client"].close()
  end
  for name in pairs(package.loaded) do
    if name == "loom" or name:match("^loom%.") then
      package.loaded[name] = nil
    end
  end
  vim.cmd("silent! %bwipeout!")
  vim.g.loom_socket = nil
end

return H
