local cfg = vim.json.decode(table.concat(vim.fn.readfile(vim.env.ELSMITH_EDITOR_CONFIG), "\n"))
local group = vim.api.nvim_create_augroup("elsmith_test", {})
local exit_status
vim.cmd("filetype on")

vim.api.nvim_create_autocmd({ "BufReadPost", "BufNewFile" }, {
  group = group,
  pattern = "*.el",
  callback = function(event)
    vim.lsp.start({
      name = "elsmith",
      cmd = cfg.command,
      root_dir = vim.fs.dirname(cfg.file),
      get_language_id = function() return "emacs-lisp" end,
      exit_timeout = 10000,
      on_exit = function(code) exit_status = code end,
    }, { bufnr = event.buf })
  end,
})

local function wait(predicate, description)
  assert(vim.wait(15000, predicate, 20), "Timed out waiting for " .. description)
end

vim.cmd.edit(vim.fn.fnameescape(cfg.commonLisp))
assert(vim.bo.filetype == "lisp" and #vim.lsp.get_clients() == 0, "Common Lisp activated elsmith")
vim.cmd.edit(vim.fn.fnameescape(cfg.file))
vim.bo.shiftwidth = 8
vim.bo.expandtab = true
local buffer = vim.api.nvim_get_current_buf()
local client
wait(function()
  client = vim.lsp.get_clients({ bufnr = buffer, name = "elsmith" })[1]
  return client and client.initialized
end, "LSP initialization")

local function point(prefix)
  for row, line in ipairs(vim.api.nvim_buf_get_lines(buffer, 0, -1, true)) do
    local _, col = line:find(prefix, 1, true)
    if col then
      vim.api.nvim_win_set_cursor(0, { row, col })
      return vim.lsp.util.make_position_params(0, client.offset_encoding)
    end
  end
  error("Missing text " .. prefix)
end

local function request(method, params)
  local response, err = client:request_sync(method, params, 10000, buffer)
  assert(response and not response.err, vim.inspect(response or err))
  return response.result
end

local completion = request("textDocument/completion", point("(seq-fil"))
local candidate
for _, item in ipairs(completion.items) do
  if item.label == "seq-filter" then candidate = item; break end
end
assert(candidate and request("completionItem/resolve", candidate).documentation)
assert(client:request("textDocument/diagnostic", {
  textDocument = vim.lsp.util.make_text_document_params(buffer),
}, nil, buffer))
wait(function()
  for _, diagnostic in ipairs(vim.diagnostic.get(buffer)) do
    if diagnostic.source == "elsmith" and diagnostic.message:find("elsmith%-editor%-unused") then
      return true
    end
  end
  return false
end, "elsmith entry in vim.diagnostic")

local hover = request("textDocument/hover", point("(seq-filt"))
assert(vim.inspect(hover.contents):find("seq-filter", 1, true))

vim.lsp.buf.definition()
wait(function() return vim.api.nvim_buf_get_name(0):sub(-7) == "/seq.el" end, "seq-filter definition jump")
local destination = vim.api.nvim_buf_get_name(0)
assert(destination:sub(1, #(vim.env.XDG_CACHE_HOME .. "/elsmith/stdlib/")) ==
  vim.env.XDG_CACHE_HOME .. "/elsmith/stdlib/")
local cursor = vim.api.nvim_win_get_cursor(0)
assert(cursor[1] == cfg.definitionLine + 1 and cursor[2] == cfg.definitionColumn, vim.inspect(cursor))
assert(vim.api.nvim_get_current_line() == cfg.definitionText)

vim.api.nvim_set_current_buf(buffer)
local prepared = request("textDocument/prepareRename", point("((loc"))
assert(prepared.placeholder == "local")
vim.lsp.buf.rename("renamed")
wait(function()
  return table.concat(vim.api.nvim_buf_get_lines(buffer, 0, -1, true), "\n"):find("((renamed input)", 1, true)
end, "rename edit")
vim.lsp.buf.format({ async = false, bufnr = buffer, timeout_ms = 10000 })
local text = table.concat(vim.api.nvim_buf_get_lines(buffer, 0, -1, true), "\n") .. "\n"
assert(text == cfg.expected, text)

client:stop()
wait(function() return exit_status ~= nil and not vim.lsp.get_client_by_id(client.id) end, "shutdown and exit")
assert(exit_status == 0, exit_status)

vim.fn.writefile({ vim.json.encode({
  version = vim.version(),
  diagnostic = "elsmith-editor-unused",
  definition = cfg.definitionText,
  exitStatus = exit_status,
  commonLispUnattached = true,
}) }, cfg.result)
vim.cmd("qa!")
