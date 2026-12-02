;;; navigation.el --- Navigation fixture -*- lexical-binding: t; -*-

;;; Code:

(defvar navigation-count 0)

(defun navigation-greet (name 😀)
  "Greet NAME with 😀."
  (let ((f 1))
    (list f (f) #'f 'f name 😀 navigation-count)))

(navigation-greet "日本" 1)

(provide 'navigation)
;;; navigation.el ends here
