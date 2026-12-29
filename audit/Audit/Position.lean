import Leanassay
import LeanRustGen.Embed.elsmith.h3bb0016c750440d9.proved

instance (priority := high) : Plausible.Arbitrary Char where
  arbitrary := Plausible.Gen.elements ['a', 'b', '\n', 'é', '日', '😀'] (by decide)

instance (priority := high) : Plausible.Arbitrary String where
  arbitrary := return String.ofList (← Plausible.Gen.listOf Plausible.Arbitrary.arbitrary)

deriving instance Inhabited for proved.Resolution

open proved

private theorem split_index_in_bounds (e : Encoding) (line : String) (n i : Nat)
    (h : resolve e line n = .splitsChar i) : i < line.toList.length :=
  (resolve_split_bounds e line n i h).1

private theorem split_starts_before_position (e : Encoding) (line : String) (n i : Nat)
    (h : resolve e line n = .splitsChar i) : offset e line i < n :=
  (resolve_split_bounds e line n i h).2.1

#assay resolve using
  resolve_eq resolve_offset_roundtrip resolve_clamps_past_end resolve_inside_character
  split_index_in_bounds split_starts_before_position

#assay offset

#assay replaceRange
