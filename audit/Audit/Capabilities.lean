import Leanassay
import LeanRustGen.Embed.elsmith.h415003eb60708adb.proved

deriving instance Inhabited for proved.Session

instance (priority := high) : Plausible.Arbitrary String where
  arbitrary := Plausible.Gen.oneOf #[
    pure "utf-8", pure "utf-16", pure "utf-32", pure "additionalTextEdits",
    return String.ofList (← Plausible.Gen.listOf Plausible.Arbitrary.arbitrary)
  ]

open proved

private theorem registration_is_enabled (encodings properties : List String) :
    (negotiateSession encodings properties true false).watchedFilesRegistration = true :=
  (unrelated_preferences_cannot_expand_permissions encodings properties).1

private theorem progress_is_enabled (encodings properties : List String) :
    (negotiateSession encodings properties false true).serverProgress = true :=
  (unrelated_preferences_cannot_expand_permissions encodings properties).2.2.2.1

#assay negotiateSession using
  default_utf16 first_supported_wins supported_positions_and_client_order
  edits_require_the_declared_property declared_edit_property_grants_edits registration_is_enabled
  progress_is_enabled both_declarations_are_respected
