import Assay
import LeanRustGen.Embed.elsmith.h4b6087c101fef942.proved

instance (priority := high) : Plausible.Arbitrary String where
  arbitrary := Plausible.Gen.elements ["x", "y", "f", "g"] (by simp)

instance (priority := high) : Plausible.Arbitrary Nat where
  arbitrary := Plausible.Gen.choose Nat 0 3 (by omega) >>= fun n => return n.val

set_option assay.maxSize 12

#assay proved.resolveSymbol
#assay proved.canLocalRename
#assay proved.declaredSpecial
#assay proved.renameSite
#assay proved.keepsResolution
