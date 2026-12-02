namespace proved

structure Session where
  encoding : String
  additionalTextEdits : Bool
  watchedFilesRegistration : Bool
  serverProgress : Bool
  deriving DecidableEq, Repr

def supported (name : String) : Bool :=
  name == "utf-8" || name == "utf-16" || name == "utf-32"

def negotiateSession (preferences resolveProperties : List String)
    (watchedFilesRegistration serverProgress : Bool) : Session :=
  ⟨(preferences.find? supported).getD "utf-16",
    resolveProperties.contains "additionalTextEdits", watchedFilesRegistration, serverProgress⟩

theorem default_utf16 (properties : List String) (watched progress : Bool) :
    (negotiateSession [] properties watched progress).encoding = "utf-16" := by
  rfl

theorem first_supported_wins (name : String) (rest properties : List String)
    (watched progress : Bool) (h : supported name = true) :
    (negotiateSession (name :: rest) properties watched progress).encoding = name := by
  simp [negotiateSession, h]

theorem unsupported_preferences_are_skipped (name : String) (rest properties : List String)
    (watched progress : Bool) (h : supported name = false) :
    negotiateSession (name :: rest) properties watched progress =
      negotiateSession rest properties watched progress := by
  simp [negotiateSession, h]

theorem supported_positions_and_client_order (tail properties : List String)
    (watched progress : Bool) :
    (negotiateSession ("unknown" :: "utf-8" :: "utf-32" :: tail) properties watched progress).encoding = "utf-8" ∧
    (negotiateSession ("utf-32" :: "utf-16" :: "utf-8" :: tail) properties watched progress).encoding = "utf-32" ∧
    (negotiateSession ("utf-16" :: "utf-8" :: tail) properties watched progress).encoding = "utf-16" := by
  simp [negotiateSession, supported]

theorem edits_require_the_declared_property (encodings properties : List String)
    (watched progress : Bool) :
    (negotiateSession encodings properties watched progress).additionalTextEdits = true ↔
      "additionalTextEdits" ∈ properties := by
  simp [negotiateSession]

theorem declared_edit_property_grants_edits (encodings properties : List String)
    (watched progress : Bool) :
    (negotiateSession encodings ("additionalTextEdits" :: properties) watched progress).additionalTextEdits = true := by
  simp [negotiateSession]

theorem unrelated_preferences_cannot_expand_permissions (encodings properties : List String) :
    let registration := negotiateSession encodings properties true false
    let progress := negotiateSession encodings properties false true
    let neither := negotiateSession encodings properties false false
    registration.watchedFilesRegistration = true ∧ registration.serverProgress = false ∧
      progress.watchedFilesRegistration = false ∧ progress.serverProgress = true ∧
      neither.watchedFilesRegistration = false ∧ neither.serverProgress = false ∧
      registration.additionalTextEdits = neither.additionalTextEdits ∧
      progress.additionalTextEdits = neither.additionalTextEdits ∧
      registration.encoding = neither.encoding ∧ progress.encoding = neither.encoding := by
  simp [negotiateSession]

theorem both_declarations_are_respected (encodings properties : List String) :
    let session := negotiateSession encodings properties true true
    session.watchedFilesRegistration = true ∧ session.serverProgress = true := by
  simp [negotiateSession]

end proved
