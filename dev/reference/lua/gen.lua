-- Writes random Lua files for the check, half of them random texts and
-- half random programs.
--
-- The texts are runs of tokens that are mostly valid, put together
-- without care for the grammar, so that the lexer reads all of them:
-- long brackets of different levels, escapes of each kind, numbers, and
-- tokens that run into each other. The programs follow the grammar, so
-- that the parser reads them to the end and says which `global`s start a
-- declaration, and which tokens are attributes.
--
-- Usage: lua gen.lua <dir> <cases> <seed>

local dir, cases, seed = arg[1], tonumber(arg[2]), tonumber(arg[3])
math.randomseed(seed)
local R = math.random

local function pick(t)
  return t[R(#t)]
end

local function chance(n)
  return R(n) == 1
end

-- Random texts -------------------------------------------------------

local spaces = { " ", " ", "  ", "\t", "\n", "\n", "\r\n", "\r", "\n\r", "\v", "\f" }

local names = {
  "a", "x1", "_", "_ENV", "global", "const", "close", "self", "ifx", "do_",
  "localx", "end_", "nil0", "a.b", "é",
}

local keywords = {
  "and", "break", "do", "else", "elseif", "end", "false", "for", "function",
  "goto", "if", "in", "local", "nil", "not", "or", "repeat", "return", "then",
  "true", "until", "while",
}

local symbols = {
  "+", "-", "*", "/", "//", "%", "^", "#", "&", "~", "|", "<<", ">>", "==",
  "~=", "<=", ">=", "<", ">", "=", "(", ")", "{", "}", "[", "]", "::", ";",
  ":", ",", ".", "..", "...", "<const>", "< close >", "$", "!", "@", "?",
  "`", "\\", "[=", "[==x",
}

local function number()
  if chance(4) then
    return pick {
      "0", "12", "3.5", ".5", "5.", "1e10", "1E+5", "2e-3", "0x1F", "0Xab.cP-2",
      "0x.8p1", "0x1e+2", "0xA", "0e0", "9007199254740993", "0x7fffffffffffffff",
      "1.5e+308", "1e400", "3..2", "3abc", "1ULL", "0x", "08", "1_0", "0x1p",
    }
  end
  local hex = chance(3)
  local digits = hex and "0123456789abcdefABCDEF" or "0123456789"
  local function run(n)
    local t = {}
    for i = 1, n do
      local k = R(#digits)
      t[i] = digits:sub(k, k)
    end
    return table.concat(t)
  end
  local s = (hex and pick { "0x", "0X" } or "") .. run(R(1, 4))
  if chance(2) then s = s .. "." .. run(R(0, 3)) end
  if chance(3) then
    s = s .. (hex and pick { "p", "P" } or pick { "e", "E" })
      .. pick { "", "+", "-" } .. tostring(R(0, 99))
  end
  return s
end

local escapes = {
  "\\n", "\\\\", "\\'", '\\"', "\\a", "\\b", "\\f", "\\r", "\\t", "\\v",
  "\\x7f", "\\xAB", "\\x00", "\\u{41}", "\\u{7FFFFFFF}", "\\u{0000000041}",
  "\\u{10FFFF}", "\\0", "\\65", "\\255", "\\1234", "\\00a", "\\\n", "\\\r\n",
  "\\\n\r", "\\\r", "\\\r\r", "\\z", "\\z  \n\t x", "\\z\n\n\r\n", "\\zz",
}

local bad_escapes = { "\\q", "\\x4", "\\256", "\\u{}", "\\u{80000000}", "\\u41", "\\" }

local function short_string()
  local q = pick { '"', "'" }
  local t = { q }
  for _ = 1, R(0, 6) do
    if chance(3) then
      t[#t + 1] = chance(40) and pick(bad_escapes) or pick(escapes)
    else
      local c = pick { "a", " ", "'", '"', "]]", "--", "[[", "中", "é", "\t", "#" }
      if c ~= q then t[#t + 1] = c end
    end
  end
  if not chance(15) then t[#t + 1] = q end
  return table.concat(t)
end

local function long_body(level)
  local t = {}
  for _ = 1, R(0, 6) do
    t[#t + 1] = pick {
      "a", " ", "\n", "\r\n", "\r", "]]", "]=]", "]==]", "]", "[[", "--",
      "\\n", '"', "'",
    }
  end
  if not chance(20) then t[#t + 1] = "]" .. ("="):rep(level) .. "]" end
  return table.concat(t)
end

local function long_string()
  local level = R(0, 3)
  return "[" .. ("="):rep(level) .. "[" .. long_body(level)
end

local function comment()
  if chance(2) then
    local level = R(0, 2)
    return "--[" .. ("="):rep(level) .. "[" .. long_body(level)
  end
  local t = { "--" }
  for _ = 1, R(0, 4) do
    t[#t + 1] = pick { "a", " ", "[", "[[", "=", "]]", '"', "\\", "\r", "--" }
  end
  return table.concat(t) .. pick { "\n", "\r\n", "\r", "" }
end

local function text()
  local t = {}
  if chance(10) then
    t[1] = pick {
      "#!/usr/bin/env lua\n", "\xEF\xBB\xBF", "\xEF\xBB\xBF#x\r\n", "#", "# a\r\nb",
    }
  end
  for _ = 1, R(1, 40) do
    local k = R(13)
    local tok
    if k <= 3 then tok = pick(names)
    elseif k <= 5 then tok = pick(keywords)
    elseif k <= 7 then tok = pick(symbols)
    elseif k == 8 then tok = number()
    elseif k == 9 then tok = short_string()
    elseif k == 10 then tok = long_string()
    elseif k == 11 then tok = comment()
    else tok = pick(spaces)
    end
    t[#t + 1] = tok
    if chance(2) then t[#t + 1] = pick(spaces) end
  end
  return table.concat(t)
end

-- Random programs ----------------------------------------------------

local program_names = { "x", "y", "global", "const", "close", "f", "t" }

local separators = {
  " ", " ", " ", "\n", "\t", " --[[ c ]] ", " -- c\n", "\n\n", " --[==[\n]]]==] ",
}

local expr, block

local function attnames(is_global)
  local t = {}
  if chance(4) then t[#t + 1] = "<const>" end
  local closed = is_global
  for i = 1, R(1, 3) do
    if i > 1 then t[#t + 1] = "," end
    t[#t + 1] = pick(program_names)
    if chance(3) then
      if not closed and chance(2) then
        t[#t + 1] = "<close>"
        closed = true
      else
        t[#t + 1] = pick { "<const>", "< const >" }
      end
    end
  end
  return table.concat(t, " ")
end

local function exprs(depth)
  local t = { expr(depth) }
  for _ = 2, R(1, 3) do
    t[#t + 1] = ","
    t[#t + 1] = expr(depth)
  end
  return table.concat(t, " ")
end

local function call(depth)
  local prefix = pick {
    pick(program_names),
    pick(program_names) .. " . " .. pick(program_names),
    "( " .. expr(depth) .. " )",
  }
  return prefix .. " " .. pick {
    "( )",
    "( " .. exprs(depth) .. " )",
    '"s"',
    "[[s]]",
    "{ }",
    ": " .. pick(program_names) .. " ( )",
  }
end

function expr(depth)
  local k = depth > 3 and R(4) or R(9)
  if k == 1 then return pick(program_names)
  elseif k == 2 then return pick { "1", "0x10", "2.5", "nil", "true", "...", "'s'", "[==[s]==]" }
  elseif k == 3 then return pick { "{ }", "{ " .. pick(program_names) .. " = 1 }" }
  elseif k == 4 then return pick(program_names) .. " . " .. pick(program_names)
  elseif k == 5 then
    return expr(depth + 1) .. " "
      .. pick { "+", "..", "<", ">", "<=", "==", "and", "or", "//", "<<", "~", "*" }
      .. " " .. expr(depth + 1)
  elseif k == 6 then return pick { "-", "not", "#", "~" } .. " " .. expr(depth + 1)
  elseif k == 7 then return "( " .. expr(depth + 1) .. " )"
  elseif k == 8 then return call(depth + 1)
  else return "function ( ... ) " .. block(depth + 1, false) .. " end"
  end
end

local function statement(depth, in_loop)
  local k = depth > 2 and R(5) or R(11)
  if k == 1 then
    local s = "local " .. attnames(false)
    if chance(2) then s = s .. " = " .. exprs(depth) end
    return s
  elseif k == 2 then
    if chance(4) then return "global " .. pick { "", "<const> " } .. "*" end
    local s = "global " .. attnames(true)
    if chance(3) then s = s .. " = " .. exprs(depth) end
    return s
  elseif k == 3 then return call(depth)
  elseif k == 4 then return ";"
  elseif k == 5 then return in_loop and "break" or "global *"
  elseif k == 6 then
    return pick { "global", "local" } .. " function " .. pick(program_names)
      .. " ( ... ) " .. block(depth + 1, false) .. " end"
  elseif k == 7 then return "do " .. block(depth + 1, in_loop) .. " end"
  elseif k == 8 then
    return "if " .. expr(depth) .. " then " .. block(depth + 1, in_loop)
      .. (chance(2) and " else " .. block(depth + 1, in_loop) or "") .. " end"
  elseif k == 9 then
    return "while " .. expr(depth) .. " do " .. block(depth + 1, true) .. " end"
  elseif k == 10 then
    return "for " .. pick(program_names) .. " = 1 , 2 do " .. block(depth + 1, true) .. " end"
  else
    return "repeat " .. block(depth + 1, true) .. " until " .. expr(depth)
  end
end

function block(depth, in_loop)
  local t = {}
  for i = 1, R(0, depth > 2 and 2 or 6) do
    t[i] = statement(depth, in_loop)
  end
  if chance(4) then t[#t + 1] = "return " .. (chance(2) and exprs(depth) or "") end
  return table.concat(t, " ")
end

-- Undeclared names are errors in the scope of a global declaration, so
-- each program declares them all first.
local function program()
  local s = "global *\n" .. block(0, false)
  -- Put a random separator between the tokens, which are apart by one
  -- space.
  return (s:gsub(" ", function() return pick(separators) end))
end

for i = 1, cases do
  local f = assert(io.open(string.format("%s/%05d.lua", dir, i), "wb"))
  f:write(i % 2 == 0 and text() or program())
  f:close()
end
