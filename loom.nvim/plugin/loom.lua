vim.api.nvim_create_user_command("Loom", function()
  require("loom.ui").open()
end, { desc = "List the loom notes of the current worktree" })
