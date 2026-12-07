vim.cmd('filetype on')
dofile(vim.env.TSK_NVIM_CONFIG)
vim.cmd('edit draft.tsk')
local buf = vim.api.nvim_get_current_buf()
vim.api.nvim_buf_set_lines(buf, 0, -1, false, { '😀 [[review/tsk-1]] [[jira-9]] [[tsk-' })

assert(vim.wait(5000, function()
  local warnings = vim.diagnostic.get(buf)
  return #warnings == 1 and warnings[1].severity == vim.diagnostic.severity.WARN
    and warnings[1].col == #'😀 ' and warnings[1].end_col == #'😀 [[review/tsk-1]]'
end), 'Expected a warning on the unresolved review link')

vim.api.nvim_buf_set_lines(buf, 0, -1, false, { '😀 [[tsk-1]] [[jira-9]] [[tsk-' })
assert(vim.wait(5000, function() return #vim.diagnostic.get(buf) == 0 end), 'Stale warning')
assert(vim.bo[buf].modified and vim.fn.filereadable('draft.tsk') == 0)
