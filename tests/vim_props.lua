-- Runs keys in Neovim for tests/vim_props.rs.
--
-- The case comes on stdin: a line with the cursor's row and byte column,
-- a line with the keys in Neovim's notation, a line with the type of the
-- unnamed register (v or V) and one with its text, then the lines of the
-- text. The keys, the register and the lines are in hex, so that any
-- bytes get through. The
-- result is printed after a line "RESULT", because Neovim prints its own
-- messages too: the cursor and mode, the unnamed register's type and
-- text, and the lines, ending with "END".

local function unhex(s)
  return (s:gsub('..', function(h) return string.char(tonumber(h, 16)) end))
end

local function hex(s)
  return (s:gsub('.', function(c) return string.format('%02x', c:byte()) end))
end

local fields = vim.split(io.read('*a'), '\n', { plain = true })
local row, col = fields[1]:match('^(%d+) (%d+)$')
local keys = unhex(fields[2])
local regtype = fields[3]
local reg = unhex(fields[4])
local lines = {}
for i = 5, #fields - 1 do
  lines[#lines + 1] = unhex(fields[i])
end

-- tergi's text box draws tabs 4 columns wide, doesn't indent new lines,
-- and types a tab as a tab. Paragraphs end only at empty lines there, not at nroff macros,
-- and `J` doesn't remove comment leaders.
vim.o.tabstop = 4
vim.o.autoindent = false
vim.o.smarttab = false
vim.o.paragraphs = ''
vim.o.sections = ''
vim.o.formatoptions = ''
-- The text box draws the cursor on the first column of a tab, and Vim
-- does too with 'list' set. Without it, Vim's normal mode takes the last
-- column for where the cursor is, and it caches that in ways that leave
-- `j` and `k` aiming for one column or the other.
vim.wo.list = true
vim.wo.listchars = 'tab:  '

-- Without undo levels, setting the text leaves nothing to undo.
vim.o.undolevels = -1
vim.api.nvim_buf_set_lines(0, 0, -1, false, lines)
vim.o.undolevels = 1000

vim.api.nvim_win_set_cursor(0, { tonumber(row) + 1, tonumber(col) })
-- With an empty register, `p` is an error, and an error drops the keys
-- after it. Someone typing them would see them run.
vim.fn.setreg('"', reg, regtype)
-- `t` makes the keys count as typed, so that undo steps end where they
-- would for a person typing them.
vim.api.nvim_feedkeys(vim.api.nvim_replace_termcodes(keys, true, false, true), 'xt', false)

local cur = vim.api.nvim_win_get_cursor(0)
local out = {
  'RESULT',
  string.format('%d %d %s', cur[1] - 1, cur[2], vim.api.nvim_get_mode().mode),
  vim.fn.getregtype('"'),
  hex(vim.fn.getreg('"')),
}
for _, l in ipairs(vim.api.nvim_buf_get_lines(0, 0, -1, false)) do
  out[#out + 1] = hex(l)
end
out[#out + 1] = 'END'
io.write('\n' .. table.concat(out, '\n') .. '\n')
