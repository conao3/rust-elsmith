import Assay
import LeanRustGen.Embed.elsmith.h924405eccd170922.proved

instance (priority := high) : Plausible.Arbitrary String where
  arbitrary := Plausible.Gen.elements [":test", ":key", ":other"] (by simp)

instance (priority := high) : Plausible.Arbitrary Nat where
  arbitrary := Plausible.Gen.choose Nat 0 3 (by omega) >>= fun n => return n.val

set_option assay.maxSize 12

#assay proved.activeParameter
#assay proved.activeFrom
#assay proved.keyIndex
#assay proved.governingKey
