-- Neovim 0.11+: load this file from init.lua.
vim.filetype.add({ extension = { tsk = 'tsk' } })
vim.api.nvim_set_hl(0, '@lsp.type.variable.tsk', { link = 'Underlined', default = true })

-- Task definitions are snapshots. Keep their text and modelines inactive.
vim.api.nvim_create_autocmd('BufReadPre', {
  pattern = 'tsk-lsp-*.tsk-view',
  callback = function(ev)
    vim.bo[ev.buf].modeline = false
    vim.bo[ev.buf].swapfile = false
  end,
})
vim.api.nvim_create_autocmd('BufReadPost', {
  pattern = 'tsk-lsp-*.tsk-view',
  callback = function(ev)
    vim.bo[ev.buf].readonly = true
    vim.bo[ev.buf].modifiable = false
  end,
})

vim.lsp.config('tsk', {
  cmd = { 'tsk', 'lsp' },
  filetypes = { 'tsk' },
  root_dir = function(buf, on_dir)
    -- Task editors can open a temporary .tsk file outside the repository.
    on_dir(vim.fs.root(buf, '.git') or vim.fn.getcwd())
  end,
  on_attach = function(client, buf)
    local diagnostics = vim.lsp.diagnostic.get_namespace(client.id, false)
    vim.diagnostic.config({ update_in_insert = true }, diagnostics)
    vim.keymap.set('n', 'gd', vim.lsp.buf.definition, { buffer = buf })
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
