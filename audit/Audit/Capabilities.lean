import Assay
import LeanRustGen.Embed.elsmith.h415003eb60708adb.proved

deriving instance Inhabited for proved.Session

instance (priority := high) : Plausible.Arbitrary String where
  arbitrary := Plausible.Gen.oneOf #[
    pure "utf-8", pure "utf-16", pure "utf-32", pure "additionalTextEdits",
    return String.ofList (← Plausible.Gen.listOf Plausible.Arbitrary.arbitrary)
  ]

#assay proved.negotiateSession
