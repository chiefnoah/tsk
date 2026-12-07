vim.cmd('filetype on')
dofile(vim.env.TSK_NVIM_CONFIG)
vim.cmd('edit draft.tsk')
local buf = vim.api.nvim_get_current_buf()
local original = '😀 [[review/tsk-1]] and [[review/tsk-1]]'
local function type_keys(keys)
  vim.api.nvim_feedkeys(vim.api.nvim_replace_termcodes(keys, true, false, true), 'mtx', false)
end
type_keys('i' .. original .. '<Esc>')
vim.api.nvim_win_set_cursor(0, { 1, #'😀 [[review/tsk-1]] and [[' })
assert(vim.wait(5000, function() return #vim.diagnostic.get(buf) == 2 end))

-- Select the second namespace through Neovim's normal code-action menu.
vim.ui.select = function(items, opts, choose)
  assert(#items == 2)
  for index, item in ipairs(items) do
    if opts.format_item(item):find('[[tsk/tsk-1]]: Local task', 1, true) then
      return choose(item, index)
    end
  end
  error('Missing namespace choice')
end
type_keys('gra')
assert(vim.wait(5000, function() return #vim.diagnostic.get(buf) == 1 end), 'Fix did not clear the selected warning')
assert(vim.api.nvim_get_current_line() == '😀 [[review/tsk-1]] and [[tsk/tsk-1]]')
type_keys('u')
assert(vim.api.nvim_get_current_line() == original, 'One undo must restore the draft')
assert(vim.wait(5000, function() return #vim.diagnostic.get(buf) == 2 end))
assert(vim.bo[buf].modified and vim.fn.filereadable('draft.tsk') == 0)
