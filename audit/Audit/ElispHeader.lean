import Leanassay
import LeanRustGen.Embed.elsmith.ha8db4027247d97c4.proved

def headerPieces : Array String :=
  #[";", ";; ", "#!", "-*-", "-", "*", "lexical-binding", "mode", ":", " ", "\t", "t", "nil", "\n",
    "x", "\"nil\"", "-*-\n"]

def headerText : Plausible.Gen String := do
  let pieces ← Plausible.Gen.listOf (Plausible.Gen.elements headerPieces.toList (by simp [headerPieces]))
  return String.join pieces

instance (priority := high) : Plausible.Arbitrary String where
  arbitrary := headerText

instance (priority := high) : Plausible.Arbitrary (List Char) where
  arbitrary := return (← headerText).toList

open proved

#assay parseLexicalCookie using
  parseLexicalCookie_eq emacs_differential
#assay scanLoop
#assay feed using
  first_line_must_be_a_comment hash_without_bang_is_unspecified skip_without_dash
  trailing_variables_are_not_lexical shebang_line_is_skipped standard_cookies emacs_differential
  hash_after_shebang_ends_scan
#assay readName using
  standard_cookies emacs_differential
#assay readValue using
  standard_cookies emacs_differential
#assay verdict using
  standard_cookies emacs_differential
