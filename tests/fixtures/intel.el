;;; intel.el --- Intelligence fixture -*- lexical-binding: t; -*-

;;; Code:

(defun intel-run (items)
  "Greet every element of ITEMS."
  (navigation-greet "日本😀" (length items))
  (mapcar #'1+ items))

(provide 'intel)
;;; intel.el ends here
