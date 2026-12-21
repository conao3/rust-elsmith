import Leanassay
import LeanRustGen.Embed.elsmith.h924405eccd170922.proved

instance (priority := high) : Plausible.Arbitrary String where
  arbitrary := Plausible.Gen.elements [":test", ":key", ":other"] (by simp)

instance (priority := high) : Plausible.Arbitrary Nat where
  arbitrary := Plausible.Gen.choose Nat 0 3 (by omega) >>= fun n => return n.val

set_option assay.maxSize 12

open proved

private theorem rest_argument_example :
    activeParameter [.positional, .positional, .rest] [none, none, none, none] none = some 2 :=
  active_examples.1

private theorem keyword_argument_example :
    activeParameter [.positional, .key ":test", .key ":key"] [none] (some ":key") = some 2 :=
  active_examples.2.1

private theorem keyword_value_example :
    activeParameter [.positional, .key ":test", .key ":key"] [none, some ":test"] none = some 1 :=
  active_examples.2.2.1

private theorem unknown_keyword_example :
    activeParameter [.positional, .key ":test"] [none, some ":nope"] none = none :=
  active_examples.2.2.2.2.1

#assay activeParameter using
  active_positional active_rest rest_argument_example keyword_argument_example keyword_value_example

#assay activeFrom

#assay keyIndex using
  key_found key_missing keyword_argument_example keyword_value_example unknown_keyword_example

#assay governingKey using
  governing_value governing_keyword keyword_argument_example keyword_value_example
