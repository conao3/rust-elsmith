;;; dynamic.el --- Dynamic binding fixture -*- lexical-binding: nil -*-
(defvar dynamic-level 1)
(defun dynamic-run (value)
  (let ((dynamic-level (1+ dynamic-level))
        (other value))
    (setq other (* other dynamic-level))
    (funcall #'ignore other)))
