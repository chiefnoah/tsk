-- A separate editor stays in insert mode while the test inspects its completion menu.
local editor = vim.fn.jobstart({ vim.v.progpath, '--embed', '--clean' }, { rpc = true })
local function rpc(method, ...)
  return vim.rpcrequest(editor, method, ...)
end
local function eval(code)
  return rpc('nvim_exec_lua', code, {})
end
rpc('nvim_ui_attach', 100, 24, { rgb = true })
eval([[dofile(vim.env.TSK_NVIM_CONFIG); vim.cmd('edit draft.tsk')]])
assert(vim.wait(5000, function()
  return eval([[return vim.fn.maparg('<C-Space>', 'i') ~= '']])
end), 'No completion provider')

local function complete(query, label, title)
  local prefix = rpc('nvim_get_current_line')
  rpc('nvim_input', 'A[[' .. query)
  assert(vim.wait(5000, function() return rpc('nvim_get_current_line') == prefix .. '[[' .. query end))
  rpc('nvim_input', '<C-Space>')
  assert(vim.wait(5000, function()
    local items = eval([[return vim.fn.complete_info({'items'}).items]])
    return items[1] and items[1].abbr == label and items[1].menu:find(title, 1, true)
  end), 'Missing completion for ' .. query)
  rpc('nvim_input', '<Tab><Esc>')
  assert(vim.wait(5000, function()
    return rpc('nvim_get_current_line') == prefix .. '[[' .. label .. ']]'
  end), 'Wrong insertion: ' .. rpc('nvim_get_current_line'))
end

complete('rty bkof', 'tsk-1', 'exponential backoff')
complete('review/rty bkof', 'review/tsk-1', 'Review policy')
complete('tsk-1', 'tsk-1', 'Queue policy')
complete('review/tsk-1', 'review/tsk-1', 'Review policy')
assert(eval([[return vim.bo.modified and vim.fn.filereadable('draft.tsk') == 0]]))
vim.fn.jobstop(editor)
