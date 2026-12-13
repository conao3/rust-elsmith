;;; guarded.el --- Shapes of a guarded Eglot change -*- lexical-binding: t -*-

;; Version: 0.1
;; Package-Requires: ((emacs "26.3") (jsonrpc "1.0.24") (project "0.11.2"))

;;; Commentary:

;; A reduced copy of the forms that Eglot uses to start a server with a
;; connection-local application.  The variable is read only under a
;; `boundp' guard and let-bound elsewhere.  The function call inside the
;; guard is not covered because the guard tests a different symbol.

;;; Code:

(require 'jsonrpc)
(require 'project)

(defvar connection-local-default-application) ; Emacs 29.1
(declare-function connection-local-get-profiles "files-x" (criteria))
(declare-function connection-local-criteria-for-default-directory "files-x"
                  (&optional application))

(defun guarded--application ()
  "Return the connection-local application for starting a server."
  (when (boundp 'connection-local-default-application)
    (if (and (file-remote-p default-directory)
             (connection-local-get-profiles
              (connection-local-criteria-for-default-directory 'eglot)))
        'eglot
      connection-local-default-application)))

(defun guarded--start (contact)
  "Start a process for CONTACT in the current project."
  (let ((default-directory (project-root (project-current)))
        (connection-local-default-application
         (guarded--application)))
    (add-hook 'after-set-visited-file-name-hook #'ignore nil t)
    (jsonrpc-process-connection :process (make-process :name "server"
                                                       :command contact))))

(provide 'guarded)
;;; guarded.el ends here
