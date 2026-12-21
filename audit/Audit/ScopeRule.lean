import Leanassay
import LeanRustGen.Embed.elsmith.h4b6087c101fef942.proved

instance (priority := high) : Plausible.Arbitrary String where
  arbitrary := Plausible.Gen.elements ["x", "y", "f", "g"] (by simp)

instance (priority := high) : Plausible.Arbitrary Nat where
  arbitrary := Plausible.Gen.choose Nat 0 3 (by omega) >>= fun n => return n.val

set_option assay.maxSize 12

open proved

private theorem let_binds_value : resolveSymbol true [] letChain .value "f" = .lexical 0 :=
  lisp2_example.1

private theorem unused_name_is_accepted : canLocalRename true [] 0 "z" captureSites = true :=
  capture_is_rejected.2

private theorem declared_special_new_name_is_rejected :
    canLocalRename true ["y"] 0 "y" [⟨[.binder .value "x" 0], .value, "x"⟩] = false :=
  special_new_name_is_rejected.1

#assay resolveSymbol using
  namespaces_are_independent innermost_binder_wins other_names_are_skipped
  function_bindings_are_lexical declared_special_binding_is_dynamic later_declaration_does_not_apply
  undeclared_lexical_binding dynamic_files_bind_values_dynamically lisp2_example capture_is_rejected
  other_namespace_does_not_capture special_new_name_is_rejected

#assay canLocalRename

#assay declaredSpecial using
  declaredSpecial_iff let_binds_value unused_name_is_accepted other_namespace_does_not_capture

#assay renameSite using
  renamed_sites_follow_the_binder other_sites_keep_their_name capture_is_rejected
  other_namespace_does_not_capture declared_special_new_name_is_rejected

#assay keepsResolution
