;;; compare.el --- Check tergi's Emacs Lisp tokens with Emacs's reader  -*- lexical-binding: t -*-

;; Reads each file in modes.txt with Emacs's reader, and checks tergi's
;; tokens for it, which the dump wrote to tokens/<n>.tok. For a whole
;; file, it checks that
;;
;; - every symbol that the reader read starts a token, and that token is
;;   one symbol of the right kind: a constant for `nil' and `t', a keyword
;;   for keywords, and an identifier for the rest,
;; - every identifier, keyword and constant token reads as such symbols
;;   or as characters, every number token reads as numbers, and every run
;;   of string and escape tokens reads as strings,
;; - the escapes in a string read as the reader reads them there, and its
;;   plain parts have no backslashes,
;; - each datum at the top level starts at the first token after it that
;;   isn't a comment, and
;; - everything outside the tokens is whitespace to the reader.
;;
;; Files that the reader fails on are skipped, since the reader says
;; nothing about them. On a line of atoms, the data that the reader reads
;; must be the tokens there, with the right kinds. Lines that the reader
;; fails on are skipped.
;;
;; `read-positioning-symbols' says where each symbol starts, except
;; symbols that it leaves bare: `nil', the empty symbols `##', `#:' and
;; `#_', and symbols in records, char-tables, byte-code and strings with
;; properties.
;; Usage: emacs --batch -Q -l compare.el WORK

(require 'cl-lib)

(defconst tergi-show 12
  "How many disagreements to print.")

(defvar tergi-shown 0)
(defvar tergi-failed 0)
(defvar tergi-file nil
  "The file being checked, for messages.")
(defvar tergi-file-problems 0
  "How many disagreements the file being checked has.")

(defun tergi-problem (pos fmt &rest args)
  "Report a disagreement at POS. Only the first two in a file print."
  (cl-incf tergi-failed)
  (cl-incf tergi-file-problems)
  (when (and (< tergi-shown tergi-show) (<= tergi-file-problems 2))
    (cl-incf tergi-shown)
    (princ (format "%s:%d: %s\n" tergi-file (line-number-at-pos pos t)
                   (apply #'format fmt args)))))

(defun tergi-text (start end)
  (buffer-substring-no-properties start end))

(defun tergi-tokens (path)
  "The tokens in PATH, for the text in the current buffer.
Each is a vector of its start, its end and its kind, a symbol such as
`Comment'. The offsets in PATH are bytes, which this turns into
positions."
  (let (raw)
    (with-temp-buffer
      (insert-file-contents path)
      (while (re-search-forward "^\\([0-9]+\\) \\([0-9]+\\) \\([A-Za-z]+\\)$" nil t)
        (push (list (string-to-number (match-string 1))
                    (string-to-number (match-string 2))
                    (intern (match-string 3)))
              raw)))
    (vconcat (mapcar (lambda (tok)
                       (vector (byte-to-position (1+ (nth 0 tok)))
                               (byte-to-position (1+ (nth 1 tok)))
                               (nth 2 tok)))
                     (nreverse raw)))))

(defun tergi-whitespace-p (c)
  "Whether the reader skips C as whitespace."
  (or (<= c 32) (= c #xA0)))

(defun tergi-symbol-kind (sym)
  (cond ((memq sym '(nil t)) 'Constant)
        ((keywordp sym) 'Keyword)
        (t 'Identifier)))

(defun tergi-read-at (pos)
  "Read a datum at POS. Return its value and where it ends, or nil if
the reader fails."
  (save-excursion
    (goto-char pos)
    (condition-case nil
        (let ((obj (read (current-buffer))))
          (cons obj (point)))
      (error nil))))

(defun tergi-read-pieces (start end)
  "Read data one after another from START. Return a list of their
starts, values and ends, or nil unless the last one ends at END."
  (let ((pos start) out)
    (catch 'fail
      (while (< pos end)
        (let ((r (tergi-read-at pos)))
          (unless (and r (<= (cdr r) end))
            (throw 'fail nil))
          (push (list pos (car r) (cdr r)) out)
          (setq pos (cdr r))))
      (nreverse out))))

(defun tergi-locate (obj located seen)
  "Add each symbol in OBJ that has a position to LOCATED."
  (let ((stack (list obj)))
    (while stack
      (let ((x (pop stack)))
        (cond
         ((symbol-with-pos-p x)
          (puthash (symbol-with-pos-pos x) (bare-symbol x) located))
         ((and (or (consp x) (vectorp x)) (not (gethash x seen)))
          (puthash x t seen)
          (if (consp x)
              (progn (push (car x) stack) (push (cdr x) stack))
            (mapc (lambda (y) (push y stack)) x))))))))

;;; Whole files

(defun tergi-check-symbols (tok located matched bare)
  "Check an identifier, keyword or constant token.
BARE is a list of the regions where symbols have no positions."
  (let* ((s (aref tok 0)) (e (aref tok 1)) (kind (aref tok 2))
         (pieces (tergi-read-pieces s e)))
    (unless pieces
      (tergi-problem s "the reader doesn't read %S, a %s token, as whole data"
                     (tergi-text s e) kind))
    (pcase-dolist (`(,q ,obj ,end) pieces)
      (let* ((text (tergi-text q end))
             ;; The position of `#:x' or `#_x' is that of its name.
             (named (if (string-match-p "\\`#[:_]" text) (+ q 2) q)))
        (cond
         ((eq (char-after q) ??)
          (unless (and (integerp obj) (eq kind 'Constant))
            (tergi-problem q "the reader reads %S as %S, but it's in a %s token"
                           text obj kind)))
         ((not (symbolp obj))
          (tergi-problem q "the reader reads %S as %S, but it's in a %s token"
                         text obj kind))
         ((not (eq kind (tergi-symbol-kind obj)))
          (tergi-problem q "%S is a %s token, but the reader reads the symbol %S"
                         text kind obj))
         ((gethash named located)
          (puthash named t matched))
         ((not (or (null obj)
                   (member text '("##" "#:" "#_"))
                   (cl-some (lambda (r) (and (<= (car r) q) (< q (cdr r)))) bare)))
          (tergi-problem q "%S is a %s token, but the reader read no symbol there"
                         text kind)))))))

(defun tergi-check-numbers (tok)
  (let* ((s (aref tok 0)) (e (aref tok 1))
         (pieces (tergi-read-pieces s e)))
    (unless (and pieces (cl-every (lambda (p) (numberp (nth 1 p))) pieces))
      (tergi-problem s "the reader doesn't read %S, a number token, as numbers"
                     (tergi-text s e)))))

(defun tergi-check-strings (toks i j)
  "Check the run of string and escape tokens from I up to J."
  (let* ((a (aref (aref toks i) 0))
         (b (aref (aref toks (1- j)) 1))
         (pieces (tergi-read-pieces a b)))
    (if (not (and pieces (cl-every (lambda (p) (stringp (nth 1 p))) pieces)))
        (tergi-problem a "the reader doesn't read %S, string tokens, as strings"
                       (tergi-text a b))
      (pcase-dolist (`(,q ,obj ,end) pieces)
        (let (parts)
          (cl-loop
           for k from i below j
           for tok = (aref toks k)
           for s = (max q (aref tok 0))
           for e = (min end (aref tok 1))
           when (< s e)
           do (let ((text (tergi-text s e)))
                (if (eq (aref tok 2) 'Escape)
                    (push (condition-case nil
                              (car (read-from-string (concat "\"" text "\"")))
                            (error
                             (tergi-problem s "%S isn't an escape by itself" text)
                             ""))
                          parts)
                  (when (= s q)
                    (setq text (substring text 1)))
                  (when (= e end)
                    (setq text (substring text 0 -1)))
                  (when (string-search "\\" text)
                    (tergi-problem s "%S is plain string, but has a backslash" text))
                  (push text parts))))
          (let ((lexed (string-to-multibyte (apply #'concat (nreverse parts)))))
            (unless (string= lexed (string-to-multibyte obj))
              (tergi-problem q "the reader reads %S as %S, but its escapes make %S"
                             (tergi-text q end) obj lexed))))))))

(defun tergi-check-file (toks)
  "Check the whole file in the current buffer. Return nil if the reader
fails on it."
  (let* ((n (length toks))
         (bom (eq (char-after (point-min)) #xFEFF))
         (data nil)
         (located (make-hash-table))
         (matched (make-hash-table))
         (seen (make-hash-table :test 'eq))
         (readable
          (catch 'read
            (goto-char (if bom (1+ (point-min)) (point-min)))
            (while t
              (let ((p (point)))
                (condition-case nil
                    (let ((obj (read-positioning-symbols (current-buffer))))
                      (push (cons p (point)) data)
                      (tergi-locate obj located seen))
                  ;; The end of the file is fine unless a datum was
                  ;; cut off.
                  (end-of-file
                   (throw 'read
                          (not (cl-some (lambda (tok)
                                          (and (>= (aref tok 0) p)
                                               (not (eq (aref tok 2) 'Comment))))
                                        toks))))
                  (error (throw 'read nil))))))))
    (when readable
      (setq data (nreverse data))
      ;; Each datum at the top level starts at the first token that isn't
      ;; a comment.
      (let ((i 0))
        (pcase-dolist (`(,p . ,e) data)
          (while (and (< i n)
                      (or (< (aref (aref toks i) 0) p)
                          (eq (aref (aref toks i) 2) 'Comment)))
            (cl-incf i))
          (if (or (>= i n) (>= (aref (aref toks i) 0) e))
              (tergi-problem p "the reader reads %S, but the lexer has only comments there"
                             (tergi-text p e))
            (let ((s (aref (aref toks i) 0)))
              (unless (equal (cdr (tergi-read-at s)) e)
                (tergi-problem s "the reader reads a datum from %d to %d, but the lexer's starts at %d"
                               p e s))))))
      ;; Symbols have no positions inside these.
      (let (bare)
        ;; Punctuation tokens that touch are joined, as in `(#s('.
        (seq-doseq (tok toks)
          (when (eq (aref tok 2) 'Punctuation)
            (let ((text (tergi-text (aref tok 0) (aref tok 1)))
                  (from 0))
              (while (string-match "#\\(?:s(\\|\\[\\|(\\|\\^\\^?\\[\\)" text from)
                (let* ((s (+ (aref tok 0) (match-beginning 0)))
                       (r (tergi-read-at s)))
                  (when r
                    (push (cons s (cdr r)) bare)))
                (setq from (match-end 0))))))
        (let ((i 0))
          (while (< i n)
            (let ((tok (aref toks i)))
              (pcase (aref tok 2)
                ((or 'Identifier 'Keyword 'Constant)
                 (tergi-check-symbols tok located matched bare))
                ('Number (tergi-check-numbers tok))
                ((or 'String 'Escape)
                 (let ((j (1+ i)))
                   (while (and (< j n)
                               (memq (aref (aref toks j) 2) '(String Escape))
                               (= (aref (aref toks j) 0) (aref (aref toks (1- j)) 1)))
                     (cl-incf j))
                   (tergi-check-strings toks i j)
                   (setq i (1- j))))))
            (cl-incf i))))
      (maphash (lambda (pos sym)
                 (unless (gethash pos matched)
                   (let ((tok (seq-find (lambda (tok) (= (aref tok 0) pos)) toks)))
                     (tergi-problem pos "the reader reads the symbol %S, but the lexer has %s"
                                    sym (if tok (format "a %s token" (aref tok 2))
                                          "no token there")))))
               located)
      ;; Everything between the tokens is whitespace.
      (let ((pos (if bom (1+ (point-min)) (point-min))))
        (seq-doseq (tok (vconcat toks (vector (vector (point-max) (point-max) nil))))
          (while (< pos (aref tok 0))
            (unless (tergi-whitespace-p (char-after pos))
              (tergi-problem pos "%S has no token, but isn't whitespace"
                             (char-to-string (char-after pos)))
              (setq pos (aref tok 0)))
            (cl-incf pos))
          (setq pos (max pos (aref tok 1)))))
      t)))

;;; Lines of atoms

(defun tergi-want-atoms (line start)
  "The tokens that the data the reader reads on LINE should have, with
LINE starting at START. Return `fail' if the reader fails on it."
  (let ((pos 0) (len (length line)) want)
    (catch 'fail
      (while (progn
               (while (and (< pos len) (tergi-whitespace-p (aref line pos)))
                 (cl-incf pos))
               (< pos len))
        (let* ((r (condition-case nil
                      (read-from-string line pos)
                    (error (throw 'fail 'fail))))
               (obj (car r))
               (kind (cond ((and (eq (aref line pos) ??) (integerp obj)) 'Constant)
                           ((numberp obj) 'Number)
                           ((symbolp obj) (tergi-symbol-kind obj))
                           (t (throw 'fail 'fail))))
               (last (car want)))
          ;; tergi joins tokens of the same kind that touch, except
          ;; identifiers.
          (if (and last (= (nth 1 last) (+ start pos)) (eq (nth 2 last) kind)
                   (not (eq kind 'Identifier)))
              (setcar (cdr last) (+ start (cdr r)))
            (push (list (+ start pos) (+ start (cdr r)) kind) want))
          (setq pos (cdr r))))
      (nreverse want))))

(defun tergi-check-atoms (toks stats)
  "Check each line of atoms in the current buffer, and count them in STATS."
  (let ((i 0) (n (length toks)))
    (goto-char (point-min))
    (while (not (eobp))
      (let* ((ls (line-beginning-position))
             (le (line-end-position))
             (line (tergi-text ls le))
             (want (tergi-want-atoms line ls)))
        (while (and (< i n) (<= (aref (aref toks i) 1) ls))
          (cl-incf i))
        (if (eq want 'fail)
            (cl-incf (alist-get "random atoms (lines the reader fails on)" (car stats)
                                0 nil #'equal))
          (cl-incf (alist-get "random atoms (lines)" (car stats) 0 nil #'equal))
          (let ((have (cl-loop for k from i below n
                               for tok = (aref toks k)
                               while (< (aref tok 0) le)
                               collect (list (max ls (aref tok 0))
                                             (min le (aref tok 1))
                                             (aref tok 2)))))
            (unless (equal want have)
              (tergi-problem ls "%S: the reader reads %S, but the lexer has %S"
                             line
                             (mapcar (lambda (w) (list (tergi-text (nth 0 w) (nth 1 w)) (nth 2 w)))
                                     want)
                             (mapcar (lambda (h) (list (tergi-text (nth 0 h) (nth 1 h)) (nth 2 h)))
                                     have))))))
      (forward-line 1))))

;;; Main

(let* ((work (expand-file-name (car command-line-args-left)))
       ;; `#$' reads the name of the file being loaded, which would be
       ;; this one.
       (load-file-name nil)
       (stats (list nil))
       (n 0))
  (with-temp-buffer
    (insert-file-contents (expand-file-name "modes.txt" work))
    (dolist (line (split-string (buffer-string) "\n" t))
      (let* ((mode (substring line 0 1))
             (path (substring line 2))
             (tokens (expand-file-name (format "tokens/%d.tok" n) work))
             (group (pcase mode ("f" "Emacs source") ("t" "random texts") (_ nil))))
        (cl-incf n)
        (cond
         ;; The dump skips files that aren't UTF-8.
         ((not (file-exists-p tokens))
          (cl-incf (alist-get "files that aren't UTF-8" (car stats) 0 nil #'equal)))
         (t
          (with-temp-buffer
            (let ((coding-system-for-read 'utf-8-unix))
              (insert-file-contents path))
            (setq tergi-file path
                  tergi-file-problems 0)
            (let ((toks (tergi-tokens tokens)))
              (if (null group)
                  (tergi-check-atoms toks stats)
                (let ((key (if (tergi-check-file toks)
                               (concat group " (files)")
                             (concat group " (files the reader fails on)"))))
                  (cl-incf (alist-get key (car stats) 0 nil #'equal))))))))))
    (dolist (s (sort (car stats) (lambda (a b) (string< (car a) (car b)))))
      (princ (format "%7d %s\n" (cdr s) (car s))))
    (princ (format "%d disagreements\n" tergi-failed))
    (kill-emacs (if (zerop tergi-failed) 0 1))))

;;; compare.el ends here
