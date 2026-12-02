;;; -*- lexical-binding: t; -*-

(require 'cl-lib)
(require 'json)
(require 'flymake)
(require 'xref)

(defconst elsmith-test-config
  (json-parse-string
   (with-temp-buffer
     (insert-file-contents (getenv "ELSMITH_EDITOR_CONFIG"))
     (buffer-string))
   :object-type 'plist :array-type 'list))

(defvar elsmith-test-server nil)
(defconst elsmith-test-vowls (equal (plist-get elsmith-test-config :editor) "vowls"))

(defun elsmith-test-wait (predicate description)
  (let ((deadline (+ (float-time) 15)))
    (while (not (funcall predicate))
      (when (> (float-time) deadline)
        (error "Timed out waiting for %s" description))
      (accept-process-output nil 0.05))))

(defun elsmith-test-request (method params)
  (if elsmith-test-vowls
      (vow-wait (vowls-request elsmith-test-server method params) 10)
    (jsonrpc-request elsmith-test-server method params :timeout 10)))

(defun elsmith-test-point (prefix)
  (goto-char (point-min))
  (search-forward prefix)
  (if elsmith-test-vowls
      (vowls-position-params elsmith-test-server)
    (eglot--TextDocumentPositionParams)))

(defun elsmith-test-flush ()
  (if elsmith-test-vowls
      (vowls-send-changes)
    (eglot--signal-textDocument/didChange)))

(defun elsmith-test-dogfood (file)
  (let ((buffer (find-file file)))
    (unwind-protect
        (progn
          (vowls-ensure)
          (elsmith-test-wait (lambda () (memq elsmith-test-server vowls--opened))
                             "vowls.el didOpen")
          (let* ((hover (elsmith-test-request :textDocument/hover
                                              (elsmith-test-point "(vowls--comm")))
                 (contents (plist-get hover :contents)))
            (cl-assert (string-match-p "vowls--command" (format "%S" contents))))
          (let ((backend (xref-find-backend)))
            (xref-find-definitions (xref-backend-identifier-at-point backend)))
          (elsmith-test-wait (lambda () (and buffer-file-name
                                            (string-suffix-p "/vowls-server.el" buffer-file-name)))
                             "vowls--command definition jump")
          (cl-assert (looking-at-p "vowls--command"))
          (switch-to-buffer buffer)
          (let ((expected (replace-regexp-in-string
                           "(let ((name (file-name-nondirectory"
                           "(let ((server-name (file-name-nondirectory"
                           (replace-regexp-in-string "(concat name" "(concat server-name"
                                                     (buffer-string) t t)
                           t t)))
            (elsmith-test-point "(let ((nam")
            (vow-wait (vowls-rename "server-name") 10)
            (cl-assert (equal (buffer-string) expected))
            (elsmith-test-flush)
            (save-buffer)
            (with-temp-buffer
              (insert-file-contents file)
              (cl-assert (equal (buffer-string) expected)))))
      (when (buffer-live-p buffer)
        (with-current-buffer buffer (set-buffer-modified-p nil))
        (kill-buffer buffer)))))

(if elsmith-test-vowls (require 'vowls) (require 'eglot))

(let* ((file (plist-get elsmith-test-config :file))
       (command (plist-get elsmith-test-config :command))
       (trusted-content (list (abbreviate-file-name file)))
       (eglot-sync-connect t)
       (eglot-connect-timeout 20)
       (eglot-autoshutdown nil)
       (enable-local-variables nil)
       (indent-tabs-mode nil)
       (buffer (find-file file))
       (needle "elsmith-editor-unused"))
  (unwind-protect
      (progn
        (if elsmith-test-vowls
            (progn
              (setq vowls-server-programs `(((emacs-lisp-mode :language-id "emacs-lisp") . ,command)))
              (vowls-ensure)
              (setq elsmith-test-server (car vowls--servers))
              (elsmith-test-wait
               (lambda () (and (vowls-server-ready-p elsmith-test-server)
                               (memq elsmith-test-server vowls--opened)))
               "vowls initialize"))
          (setq eglot-server-programs `((emacs-lisp-mode . ,command)))
          (eglot-ensure)
          (cl-letf (((symbol-function 'project-external-roots) (lambda (_) nil)))
            (run-hooks 'post-command-hook))
          (elsmith-test-wait #'eglot-current-server "Eglot initialize")
          (setq elsmith-test-server (eglot-current-server)))
        (setq-local indent-tabs-mode nil)
        (let* ((result (elsmith-test-request
                        :textDocument/completion (elsmith-test-point "(seq-fil")))
               (item (seq-find (lambda (candidate)
                                 (equal (plist-get candidate :label) "seq-filter"))
                               (plist-get result :items)))
               (resolved (and item (elsmith-test-request :completionItem/resolve item))))
          (cl-assert (plist-get resolved :documentation)))
        (flymake-start nil t)
        (elsmith-test-wait
         (lambda ()
           (cl-some (lambda (diagnostic)
                      (string-match-p (concat "Unused local variable.*" needle)
                                      (flymake-diagnostic-text diagnostic)))
                    (flymake-diagnostics)))
         "Elsmith diagnostic in Flymake")
        (let* ((hover (elsmith-test-request :textDocument/hover
                                            (elsmith-test-point "(seq-filt")))
               (contents (plist-get hover :contents)))
          (cl-assert (string-match-p "seq-filter" (format "%S" contents))))
        (setq-local xref-backend-functions
                    (if elsmith-test-vowls '(vowls-xref-backend) '(eglot-xref-backend)))
        (let ((backend (xref-find-backend)))
          (xref-find-definitions (xref-backend-identifier-at-point backend)))
        (elsmith-test-wait (lambda () (and buffer-file-name (string-suffix-p "/seq.el" buffer-file-name)))
                           "seq-filter definition jump")
        (cl-assert (file-in-directory-p buffer-file-name
                                       (expand-file-name "elsmith/stdlib" (getenv "XDG_CACHE_HOME"))))
        (cl-assert (looking-at-p "seq-filter"))
        (cl-assert (= (1- (line-number-at-pos)) (plist-get elsmith-test-config :definitionLine)))
        (cl-assert (= (current-column) (plist-get elsmith-test-config :definitionColumn)))
        (cl-assert (equal (buffer-substring-no-properties (line-beginning-position) (line-end-position))
                          (plist-get elsmith-test-config :definitionText)))
        (switch-to-buffer buffer)
        (let* ((params (elsmith-test-point "((loc"))
               (prepared (elsmith-test-request :textDocument/prepareRename params)))
          (cl-assert (equal (plist-get prepared :placeholder) "local")))
        (if elsmith-test-vowls
            (vow-wait (vowls-rename "renamed") 10)
          (eglot-rename "renamed"))
        (cl-assert (string-match-p "((renamed input)" (buffer-string)))
        (elsmith-test-flush)
        (if elsmith-test-vowls
            (vow-wait (vowls-format-buffer) 10)
          (eglot-format-buffer))
        (cl-assert (equal (buffer-string) (plist-get elsmith-test-config :expected)))
        (elsmith-test-flush)
        (when-let* ((dogfood (plist-get elsmith-test-config :dogfood)))
          (elsmith-test-dogfood dogfood)
          (switch-to-buffer buffer))
        (let ((process (jsonrpc--process elsmith-test-server)))
          (if elsmith-test-vowls
              (progn
                (vowls-shutdown elsmith-test-server)
                (elsmith-test-wait
                 (lambda () (eq (vowls-server-status elsmith-test-server) 'exited))
                 "vowls shutdown"))
            (eglot-shutdown elsmith-test-server nil 10))
          (cl-assert (eq (process-status process) 'exit))
          (cl-assert (zerop (process-exit-status process))))
        (with-temp-file (plist-get elsmith-test-config :result)
          (insert (json-serialize
                   (append (list :version emacs-version :diagnostic needle
                                 :definition (plist-get elsmith-test-config :definitionText)
                                 :exitStatus 0)
                           (when (plist-get elsmith-test-config :dogfood)
                             (list :dogfood "vowls.el hover, cross-file definition and saved rename")))))))
    (when (buffer-live-p buffer)
      (with-current-buffer buffer (set-buffer-modified-p nil))
      (kill-buffer buffer))))
