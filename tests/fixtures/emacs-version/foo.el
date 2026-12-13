;;; foo.el --- Test -*- lexical-binding: t -*-

;; Author: Test <test@example.com>
;; URL: https://example.com/foo
;; Version: 0.1
;; Package-Requires: ((emacs "26.1"))

;;; Commentary:

;; Test.

;;; Code:

(defun foo-app ()
  "Return the default application."
  connection-local-default-application)

(defun foo-name ()
  "Return the name of the current buffer's file."
  (file-name-concat "a" "b"))

(provide 'foo)
;;; foo.el ends here
