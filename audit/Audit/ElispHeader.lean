import Assay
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

#assay proved.parseLexicalCookie
#assay proved.scanLoop
#assay proved.feed
#assay proved.readName
#assay proved.readValue
#assay proved.verdict
