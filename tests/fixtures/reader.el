#!/usr/bin/env -S emacs --script
;;; reader.el --- Reader syntax fixture  -*- lexical-binding: t; -*-

;;;###autoload
(defun reader-fixture (a &optional b &rest c)
  "Docstring with \"quotes\" and \\ backslash."
  (list a b c 'quoted `(back ,a ,@c) #'car foo\ bar foo\(paren))

(defvar reader-chars
  (list ?a ?\) ?\( ?\] ?\" ?\; ?\C-x ?\M-\C-a ?\^? ?\N{LATIN SMALL LETTER A}
        ?\N{U+1F600} ?é ?\U0001F600 ?\x41 ?\101 ?\s ?\s-a ?\d ?\e ?\\ ? ?\t ?😀 ?日))

(defconst reader-numbers '(0 -1 +2 3. 1.5 -0.5 .5 1e3 1.0e+INF 0.0e+NaN #x1F #o17 #b101 #24r1k))

(defconst reader-data
  '((a . b) (a b . c) [1 [2 3] "s"] #s(hash-table test equal data (k v))
    #s(record-type slot) #("propertized" 0 3 (face bold)) #&5"\37" ## #:uninterned #_noshort
    #1=(shared . #1#) #2=[x #2#] #[257 "\300\207" [] 2]
    1+ 1- :keyword nil t \#hash ?\C-\M-\S-\H-\A-\s-z))

(defun reader-unicode ()
  "日本語 😀 docstring."
  (let ((日本 "値") (emoji "😀"))
    (concat 日本 emoji)))

#@11 skipped(x)
(provide 'reader)
;;; reader.el ends here
