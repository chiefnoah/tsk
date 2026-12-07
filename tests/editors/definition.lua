vim.cmd('filetype on')
dofile(vim.env.TSK_NVIM_CONFIG)
vim.cmd('edit draft.tsk')
local draft = vim.api.nvim_get_current_buf()
local lines = { 'Unsaved draft', '😀 [[review/tsk-1]]' }
vim.api.nvim_buf_set_lines(draft, 0, -1, false, lines)
local cursor = { 2, 12 }
vim.api.nvim_win_set_cursor(0, cursor)

assert(vim.wait(5000, function()
  local client = vim.lsp.get_clients({ bufnr = draft })[1]
  return client and client:supports_method('textDocument/definition')
end), 'No definition provider')

vim.cmd('normal gd')
assert(vim.wait(5000, function() return vim.api.nvim_get_current_buf() ~= draft end), 'No jump')
assert(vim.deep_equal(vim.api.nvim_buf_get_lines(0, 0, -1, false), { 'Review task', '', 'Review body' }))
assert(vim.bo.readonly and not vim.bo.modifiable and not vim.bo.modeline)

vim.cmd([[execute "normal! \<C-o>"]])
assert(vim.api.nvim_get_current_buf() == draft)
assert(vim.deep_equal(vim.api.nvim_win_get_cursor(0), cursor))
assert(vim.bo.modified and vim.deep_equal(vim.api.nvim_buf_get_lines(draft, 0, -1, false), lines))
assert(vim.fn.filereadable('draft.tsk') == 0)
