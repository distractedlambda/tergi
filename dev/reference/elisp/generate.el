;;; generate.el --- Collect the files for the Emacs Lisp check  -*- lexical-binding: t -*-

;; Writes random texts into the work directory, and lists them along with
;; the Lisp files from Emacs's source that prepare copied there. Each
;; file goes in files.txt for the dump, and in modes.txt with the letter
;; that tells compare.el how to check it:
;;
;; - f: a file from Emacs's source.
;; - t: a random text, made of data with whitespace and comments
;;   between them.
;; - a: random atoms, a few on each line, made of pieces of numbers,
;;   symbols and characters.
;;
;; CASES (2,000 by default) says how many random texts to make, and there
;; are ten times as many lines of atoms. SEED (1 by default) chooses them.
;; Usage: emacs --batch -Q -l generate.el WORK

(defun tergi-env-number (name default)
  (let ((value (getenv name)))
    (if (and value (not (string-empty-p value)))
        (string-to-number value)
      default)))

(defun tergi-pick (list)
  (nth (random (length list)) list))

(defun tergi-repeat (n f)
  (let (out)
    (dotimes (_ n)
      (push (funcall f) out))
    (apply #'concat out)))

;;; Atoms

(defconst tergi-atom-pieces
  '("0" "1" "7" "9" "12" "00" "." "e" "E" "+" "-" "INF" "NaN" "inf"
    "x" "X" "b" "o" "r" "a" "f" "g" "z" "Z" "nil" "t" ":" "_" "^" "&"
    "%" "!" "/" "*" "<" ">" "|" "}" "~" "$" "é" "λ" "😀" " "
    "#" "#x" "#X" "#b" "#o" "#2r" "#36r" "#24r" "#1r" "#:" "#_" "##"
    "#$" "#^" "#&" "#!"
    "?" "?" "?\\" "\\" "\\" "\\C-" "\\M-" "\\S-" "\\s-" "\\s" "\\^" "\\d"
    "\\101" "\\x41" "\\x" "\\u00e9" "\\U0001F600" "\\N{U+41}"
    "\\N{LATIN SMALL LETTER A}" "\\ " "\\(" "\\;" "\\#" "\\?")
  "Pieces of atoms. They leave out quotes, brackets and anything else
that would make a datum go on to the next line.")

(defun tergi-atom-line ()
  (let ((line (tergi-repeat (1+ (random 5))
                            (lambda () (tergi-pick tergi-atom-pieces)))))
    ;; A backslash at the end would quote the linefeed, and `#@'
    ;; skips bytes on the lines after it.
    (if (or (string-suffix-p "\\" line) (string-search "#@" line))
        (tergi-atom-line)
      line)))

;;; Texts

(defconst tergi-simple-atoms
  '("0" "-1" "+12" "1." ".5" "1.5e3" "-1.0e+INF" "0.0e+NaN" "#x1F" "#o-17"
    "#b101" "#36rZz" "123456789012345678901234567890"
    "foo" "a-b" "1+" "+" "-" "..." ".a" "a.b" "a?b" "\\(" "a\\ b" "λ" "nil"
    "t" ":kw" ":" "\\:k" "ni\\l" "#:x" "#:nil" "#_x" "#_:k" "##" "#:" "#_"
    "&rest" "%" "@x" "a|b" "e" "INF" "1e+INFx" "#$"
    "?a" "?é" "? " "?\\n" "?\\(" "?\\C-x" "?\\^?" "?\\M-\\C-a" "?\\s-a"
    "?\\s" "?\\d" "?\\101" "?\\x41" "?\\N{U+41}" "?\\N{LATIN SMALL LETTER A}"
    "??" "?\\\\" "?(" "?)" "?;" "?\"" "?\\u00e9" "?\\U0001F600"
    "?\\C-\\M-\\S-a"
    "#&5\"\\37\"" "#1=(a . #1#)" "#(\"ab\" 0 1 (face bold))" "#[0 \"\" [] 0]")
  "Atoms that the reader reads, and a few other data.")

(defconst tergi-string-pieces
  '("a" "b" " " "\n" "\r\n" "\\n" "\\\"" "\\\\" "\\x41\\ " "\\x41" "\\101" "\\1"
    "\\u00e9" "\\U0001F600" "\\N{U+41}" "\\N{LATIN SMALL\n LETTER A}" "\\C-a"
    "\\^@" "\\S-a" "\\s-" "\\s" "\\ " "\\\n" "\\(" "\\q" ";" "(" ")" "é" "\\d"
    "\\e" "\\t" "\\\r\n" "#" "?" "'"))

(defconst tergi-separators
  '(" " " " " " "  " "\n" "\n" "\t" "\r\n" " ; c (\"\n" ";\n" " #! x \"\n"
    "\u00a0" "\x01" "\n;; ?a\n")
  "Whitespace and comments.")

(defun tergi-separator ()
  (tergi-pick tergi-separators))

(defun tergi-datum (depth)
  (let ((r (random 20)))
    (cond
     ((or (>= depth 4) (< r 6)) (tergi-pick tergi-simple-atoms))
     ((< r 9)
      (concat "\"" (tergi-repeat (random 6)
                                 (lambda () (tergi-pick tergi-string-pieces)))
              "\""))
     ((< r 12) (concat "(" (tergi-data depth) ")"))
     ((< r 13)
      (concat "(" (tergi-datum (1+ depth)) (tergi-separator) "."
              (tergi-separator) (tergi-datum (1+ depth)) ")"))
     ((< r 15) (concat "[" (tergi-data depth) "]"))
     ((< r 18)
      (concat (tergi-pick '("'" "`" "," ",@" "#'"))
              (if (zerop (random 4)) (tergi-separator) "")
              (tergi-datum (1+ depth))))
     (t (concat "#s(rec" (tergi-separator) (tergi-data depth) ")")))))

(defun tergi-data (depth)
  "Some data inside a list, with whitespace and comments between them."
  (let (out)
    (dotimes (_ (random 5))
      (push (tergi-separator) out)
      (push (tergi-datum (1+ depth)) out))
    (apply #'concat (nreverse out))))

(defun tergi-text ()
  (let (out)
    (dotimes (_ (1+ (random 12)))
      (push (tergi-datum 0) out)
      (push (tergi-separator) out))
    (apply #'concat (nreverse out))))

;;; Writing the files

(let* ((work (expand-file-name (car command-line-args-left)))
       (cases (tergi-env-number "CASES" 2000))
       (seed (tergi-env-number "SEED" 1))
       (dir (expand-file-name "random" work))
       (coding-system-for-write 'utf-8-unix)
       (modes nil))
  (random (format "tergi-%d" seed))
  (delete-directory dir t)
  (make-directory dir t)
  (dotimes (k cases)
    (let ((path (expand-file-name (format "text-%d.el" k) dir)))
      (with-temp-file path (insert (tergi-text)))
      (push (cons "t" path) modes)))
  ;; A thousand lines in each file.
  (dotimes (k (max 1 (/ (* 10 cases) 1000)))
    (let ((path (expand-file-name (format "atoms-%d.el" k) dir)))
      (with-temp-file path
        (dotimes (_ 1000)
          (insert (tergi-atom-line) "\n")))
      (push (cons "a" path) modes)))
  (dolist (path (sort (directory-files-recursively
                       (expand-file-name "emacs-31.1" work) "\\.el\\'")
                      #'string<))
    (push (cons "f" path) modes))
  (setq modes (nreverse modes))
  ;; The language name keeps the dump from depending on tergi's file
  ;; name rules.
  (with-temp-file (expand-file-name "files.txt" work)
    (dolist (m modes)
      (insert "EmacsLisp\t" (cdr m) "\n")))
  (with-temp-file (expand-file-name "modes.txt" work)
    (dolist (m modes)
      (insert (car m) "\t" (cdr m) "\n")))
  (princ (format "%d files: %d random texts, %d files of atoms, %d from Emacs\n"
                 (length modes) cases
                 (seq-count (lambda (m) (equal (car m) "a")) modes)
                 (seq-count (lambda (m) (equal (car m) "f")) modes)))
  ;; Stop before Emacs takes WORK for a file to visit.
  (kill-emacs 0))

;;; generate.el ends here
