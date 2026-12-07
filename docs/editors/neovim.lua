-- Neovim 0.11+: load this file from init.lua.
vim.filetype.add({ extension = { tsk = 'tsk' } })
vim.api.nvim_set_hl(0, '@lsp.type.variable.tsk', { link = 'Underlined', default = true })

vim.lsp.config('tsk', {
  cmd = { 'tsk', 'lsp' },
  filetypes = { 'tsk' },
  root_dir = function(buf, on_dir)
    -- Task editors can open a temporary .tsk file outside the repository.
    on_dir(vim.fs.root(buf, '.git') or vim.fn.getcwd())
  end,
  on_attach = function(client, buf)
    vim.bo[buf].completeopt = 'menu,menuone,noselect'
    vim.lsp.completion.enable(true, client.id, buf, { autotrigger = true })
    vim.keymap.set('i', '<C-Space>', vim.lsp.completion.get, { buffer = buf })
    vim.keymap.set('i', '<Tab>', function()
      if vim.fn.pumvisible() == 0 then return '<Tab>' end
      if vim.fn.complete_info({ 'selected' }).selected == -1 then return '<C-n><C-y>' end
      return '<C-y>'
    end, { buffer = buf, expr = true })
  end,
})
vim.lsp.enable('tsk')
