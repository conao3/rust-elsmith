# Editor Setup

### VS Code

Create a local client extension with the two files below in a directory outside the workspace you want to edit. The selector attaches to local `.el` files. [VS Code language server guide](https://code.visualstudio.com/api/language-extensions/language-server-extension-guide)

`package.json`

```json
{
  "name": "elsmith-local",
  "version": "0.0.1",
  "publisher": "local",
  "engines": { "vscode": "^1.82.0" },
  "main": "./extension.js",
  "activationEvents": ["onLanguage:emacs-lisp"],
  "contributes": {
    "languages": [{ "id": "emacs-lisp", "aliases": ["Emacs Lisp"], "extensions": [".el"] }]
  },
  "capabilities": {
    "untrustedWorkspaces": {
      "supported": "limited",
      "description": "The language server starts when the workspace is trusted."
    },
    "virtualWorkspaces": false
  },
  "dependencies": { "vscode-languageclient": "9.0.1" }
}
```

`extension.js`

```javascript
const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

let client;

async function startClient() {
  client = new LanguageClient(
    "elsmith",
    "elsmith",
    { command: "elsmith", args: ["server", "run-server"] },
    { documentSelector: [{ scheme: "file", language: "emacs-lisp", pattern: "**/*.el" }] },
  );
  await client.start();
}

exports.activate = async function (context) {
  if (vscode.workspace.isTrusted) {
    await startClient();
  } else {
    context.subscriptions.push(vscode.workspace.onDidGrantWorkspaceTrust(startClient));
  }
};

exports.deactivate = () => client?.stop();
```

From the extension directory, run `npm install`, then launch the Extension Development Host with `code --new-window --extensionDevelopmentPath="$PWD" /path/to/project`. Use VS Code's **Manage Workspace Trust** command to allow the extension in that folder, then open an `.el` file. Trust in VS Code allows client activation. Emacs jobs still require an entry in the elsmith allowlist. [VS Code Workspace Trust guide](https://code.visualstudio.com/api/extension-guides/workspace-trust)

### Neovim

Neovim uses the `lisp` filetype for both Emacs Lisp and Common Lisp. Match `*.el` when starting elsmith.

```lua
vim.api.nvim_create_autocmd({ "BufReadPost", "BufNewFile" }, {
  pattern = "*.el",
  callback = function(event)
    vim.lsp.start({
      name = "elsmith",
      cmd = { "elsmith", "server", "run-server" },
      root_dir = vim.fs.root(event.buf, { "elsmith.toml", ".git" })
        or vim.fs.dirname(vim.api.nvim_buf_get_name(event.buf)),
      get_language_id = function() return "emacs-lisp" end,
    }, { bufnr = event.buf })
  end,
})
```

### Vim

With [vim-lsp](https://github.com/prabirshrestha/vim-lsp) installed, add this to `.vimrc`. The compound filetype keeps Vim's Lisp highlighting and activates elsmith only for `.el`. Use `:LspHover`, `:LspDefinition` and `:LspRename` from the buffer.

```vim
let g:markdown_fenced_languages = get(g:, 'markdown_fenced_languages', []) + ['elisp=lisp']

augroup elsmith_lsp
  autocmd!
  autocmd BufRead,BufNewFile *.el setlocal filetype=lisp.elsmith
  autocmd User lsp_setup call lsp#register_server({
        \ 'name': 'elsmith',
        \ 'cmd': {server_info -> ['elsmith', 'server', 'run-server']},
        \ 'allowlist': ['lisp.elsmith'],
        \ 'languageId': {server_info -> 'emacs-lisp'},
        \ })
augroup END
```

### Emacs

Choose one LSP client. For [vowls.el](https://github.com/conao3/vowls.el), use `M-x vowls-ensure` in an Emacs Lisp buffer or enable the hook below.

```elisp
(with-eval-after-load 'vowls
  (add-to-list 'vowls-server-programs
               '((emacs-lisp-mode :language-id "emacs-lisp")
                 . ("elsmith" "server" "run-server"))))
(add-hook 'emacs-lisp-mode-hook #'vowls-ensure)
```

For Eglot, use `M-x eglot` or enable `eglot-ensure` from the mode hook.

```elisp
(with-eval-after-load 'eglot
  (add-to-list 'eglot-server-programs
               '((emacs-lisp-mode :language-id "emacs-lisp")
                 . ("elsmith" "server" "run-server"))))
```

For [lsp-mode](https://emacs-lsp.github.io/lsp-mode/page/adding-new-language/), register an Emacs Lisp client and run `M-x lsp`.

```elisp
(with-eval-after-load 'lsp-mode
  (add-to-list 'lsp-language-id-configuration '(emacs-lisp-mode . "emacs-lisp"))
  (lsp-register-client
   (make-lsp-client :new-connection (lsp-stdio-connection '("elsmith" "server" "run-server"))
                    :activation-fn (lsp-activate-on "emacs-lisp")
                    :server-id 'elsmith
                    :priority 1)))
```

### Helix

Add this to `~/.config/helix/languages.toml`. It extends the built-in `elisp` language. Open an `.el` file and use `hx --health elisp` to check the configuration. [Helix language configuration](https://docs.helix-editor.com/master/languages.html)

```toml
[language-server.elsmith]
command = "elsmith"
args = ["server", "run-server"]

[[language]]
name = "elisp"
language-id = "emacs-lisp"
language-servers = ["elsmith"]
roots = ["elsmith.toml", ".git"]
```
