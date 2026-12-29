use super::*;

pub fn register_session_tests() {
    use crate::{test_eq, test_false, test_ne, test_true};
    use crate::test_case;

    test_case!("sam_password_verification", {
        let mut db = crate::security::sam::SamDatabase::new();
        let mut entry = crate::security::sam::SamEntry::new(
            "amartinper",
            crate::security::sid::sid_builtin_account(1001),
            false,
        );
        // No password set: only the empty password authenticates.
        test_true!(entry.verify_password(b""));
        test_false!(entry.verify_password(b"neodos"));

        entry.set_password(b"neodos");
        test_true!(entry.has_password());
        test_false!(entry.password_hash == [0u8; 32]);
        test_true!(entry.verify_password(b"neodos"));
        test_false!(entry.verify_password(b""));
        test_false!(entry.verify_password(b"neodos2"));

        db.add_user(entry).unwrap();
        test_true!(db.authenticate("AMARTINPER", b"neodos").is_ok());
        test_eq!(
            db.authenticate("amartinper", b"bad").err(),
            Some(SamError::BadPassword)
        );
        test_eq!(
            db.authenticate("missing", b"x").err(),
            Some(SamError::EntryNotFound)
        );
    });

    test_case!("session_lifecycle_binds_token", {
        let mut mgr = SessionManager::new();
        let id = mgr.register(None, 900, 0, 0).unwrap();
        test_eq!(mgr.get(id).unwrap().state, SessionState::LoggedOff);

        let entry = {
            let db = SAM_DB.lock();
            db.find_by_username("NeoDOS").unwrap().clone()
        };
        let token = mgr.bind(id, &entry).unwrap();
        test_eq!(token.session_id, id);
        test_true!(mgr.allows_token(&token));
        test_eq!(mgr.get(id).unwrap().state, SessionState::Active);

        mgr.logoff(id).unwrap();
        test_false!(mgr.allows_token(&token));
        // Unlock is only valid for a locked session with a live token.
        test_eq!(mgr.set_state(id, SessionState::Locked), Err(SessionError::NotActive));
        test_eq!(mgr.get(id).unwrap().state, SessionState::LoggedOff);
        test_true!(mgr.get(id).unwrap().token.is_none());

        test_true!(mgr.remove_by_ob(900));
        test_true!(mgr.get(id).is_none());
        // Closing/destroying the Session object after logoff must never
        // revive tokens that were already handed out (#969).
        test_false!(mgr.allows_token(&token));
    });

    test_case!("session_destroy_active_revokes_token", {
        let mut mgr = SessionManager::new();
        let id = mgr.register(None, 905, 0, 0).unwrap();
        let entry = {
            let db = SAM_DB.lock();
            db.find_by_username("Administrator").unwrap().clone()
        };
        let token = mgr.bind(id, &entry).unwrap();
        test_true!(mgr.allows_token(&token));
        // Destroying an ACTIVE session (without logoff) must revoke its token
        // and free the slot, not rely on a previous logoff generation bump.
        test_true!(mgr.remove_by_ob(905));
        test_false!(mgr.allows_token(&token));
        test_true!(mgr.get(id).is_none());
        let id2 = mgr.register(Some(id), 906, 0, 0).unwrap();
        test_eq!(id2, id);
        test_false!(mgr.allows_token(&token));
        mgr.remove_by_ob(906);
    });

    test_case!("session_logon_authenticates_sam", {
        let id = crate::security::SESSIONS
            .lock()
            .register(None, 901, 0, 0)
            .unwrap();
        // Bind through the production path: SAM lookup + token issuance.
        let token = logon(id, "NeoDOS", b"").unwrap();
        test_eq!(token.session_id, id);
        test_false!(token.is_admin_token());

        let admin = logon(id, "Administrator", b"neodos");
        test_eq!(
            admin,
            Err(SessionError::AlreadyActive)
        );

        crate::security::SESSIONS.lock().logoff(id).unwrap();
        test_eq!(
            logon(id, "NeoDOS", b"wrong"),
            Err(SessionError::Auth(SamError::BadPassword))
        );
        test_eq!(
            logon(id, "amartinper", b"neodos").map(|t| (t.sid, t.is_admin_token())),
            Ok((crate::security::sid::sid_builtin_account(1001), false))
        );
        crate::security::SESSIONS.lock().remove_by_ob(901);
    });

    test_case!("session_unlock_requires_password", {
        let id = crate::security::SESSIONS
            .lock()
            .register(None, 903, 0, 0)
            .unwrap();
        let token = logon(id, "amartinper", b"neodos").unwrap();
        crate::security::SESSIONS
            .lock()
            .set_state(id, SessionState::Locked)
            .unwrap();
        test_false!(token_session_valid(&token));

        test_eq!(
            unlock(id, b"bad").err(),
            Some(SessionError::Auth(SamError::BadPassword))
        );
        test_true!(unlock(id, b"neodos").is_ok());
        test_true!(token_session_valid(&token));

        crate::security::SESSIONS.lock().logoff(id).unwrap();
        test_eq!(unlock(id, b"neodos").err(), Some(SessionError::NotActive));
        crate::security::SESSIONS.lock().remove_by_ob(903);
    });

    test_case!("session_logoff_then_destroy_revokes_token", {
        let entry = {
            let db = SAM_DB.lock();
            db.find_by_username("NeoDOS").unwrap().clone()
        };
        let id = crate::security::SESSIONS.lock().register(None, 907, 0, 0).unwrap();
        let token = crate::security::SESSIONS.lock().bind(id, &entry).unwrap();
        test_true!(token_session_valid(&token));
        crate::security::SESSIONS.lock().logoff(id).unwrap();
        // Real SessionObOps::on_destroy/sys_close path after logoff.
        destroy_session(907);
        test_false!(token_session_valid(&token));
        test_false!(allows_token(&token));
        test_false!(crate::security::SESSIONS.lock().allows_token(&token));
    });

    test_case!("session_logoff_denies_access", {
        use crate::security::acl::ACCESS_READ;
        use crate::security::access::se_access_check;

        let id = crate::security::SESSIONS
            .lock()
            .register(None, 902, 0, 0)
            .unwrap();
        let entry = {
            let db = SAM_DB.lock();
            db.find_by_username("NeoDOS").unwrap().clone()
        };
        let token = crate::security::SESSIONS.lock().bind(id, &entry).unwrap();
        crate::security::SESSIONS.lock().logoff(id).unwrap();

        // A NULL descriptor would otherwise grant access; a logged-off session
        // must deny before the descriptor is consulted.
        test_false!(se_access_check(&token, None, ACCESS_READ));
        crate::security::SESSIONS.lock().remove_by_ob(902);
    });


    test_case!("session_generation_id_reuse_and_stale_admin", {
        let mut mgr = SessionManager::new();
        let id = mgr.register(None, 910, 0, 0).unwrap();
        let admin = {
            let db = SAM_DB.lock();
            db.find_by_username("Administrator").unwrap().clone()
        };
        let token1 = mgr.bind(id, &admin).unwrap();
        test_true!(token1.is_admin_token());
        test_true!(token1.is_effective_admin());
        test_true!(mgr.allows_token(&token1));

        // Destroy the object and reuse the exact same numeric id: the old
        // admin token must never regain authority in the new incarnation.
        test_true!(mgr.remove_by_ob(910));
        test_false!(mgr.allows_token(&token1));
        test_false!(token1.is_effective_admin());
        let id2 = mgr.register(Some(id), 911, 0, 0).unwrap();
        test_eq!(id2, id);
        test_false!(mgr.allows_token(&token1));
        let token2 = mgr.bind(id2, &admin).unwrap();
        test_eq!(token2.session_id, id);
        test_ne!(token1.session_generation, token2.session_generation);
        test_true!(mgr.allows_token(&token2));
        test_false!(mgr.allows_token(&token1));
        test_false!(token1.is_effective_admin());
        test_true!(token2.is_effective_admin());

        // Logoff and rebind advance the generation again; stale token2 dies.
        mgr.logoff(id2).unwrap();
        test_false!(mgr.allows_token(&token2));
        test_false!(token2.is_effective_admin());
        let token3 = mgr.bind(id2, &admin).unwrap();
        test_ne!(token2.session_generation, token3.session_generation);
        test_true!(mgr.allows_token(&token3));
        test_false!(mgr.allows_token(&token2));

        // Inherited child tokens keep the same lifetime and are revoked with it.
        let inherited = Token::inherit_from(&token3);
        test_true!(mgr.allows_token(&inherited));
        mgr.remove_by_ob(911);
        test_false!(mgr.allows_token(&inherited));
        test_false!(mgr.allows_token(&token3));
    });

    test_case!("legacy_system_and_session_one_tokens_remain_valid", {
        let system = Token::new_system();
        test_true!(allows_token(&system));
        test_true!(system.is_effective_admin());
        let admin = Token::new_admin();
        test_true!(allows_token(&admin));
        let user = Token::new_user();
        test_true!(allows_token(&user));
        // A token claiming a generation without a live slot is rejected.
        let mut forged = Token::new_user();
        forged.session_id = 5;
        forged.session_generation = 12345;
        test_false!(allows_token(&forged));
        test_false!(forged.is_effective_admin());
        let mut forged_system = Token::new_system();
        forged_system.session_generation = 7;
        test_false!(allows_token(&forged_system));
    });

    test_case!("session_exact_incarnation_guards_stale_operations", {
        let mut mgr = SessionManager::new();
        let admin = {
            let db = SAM_DB.lock();
            db.find_by_username("Administrator").unwrap().clone()
        };
        let css = {
            let db = SAM_DB.lock();
            db.find_by_username("NeoDOS").unwrap().clone()
        };
        let id = mgr.register(None, 9200, 0, 7).unwrap();
        let old_gen = mgr.get(id).unwrap().generation;
        let old_ob = 9200u64;
        let old_token = mgr.bind(id, &admin).unwrap();

        // Destroy and recreate the exact numeric id with a new object.
        test_true!(mgr.remove_by_ob(old_ob));
        let id2 = mgr.register(Some(id), 9201, 0, 9).unwrap();
        test_eq!(id2, id);
        test_false!(mgr.allows_token(&old_token));

        // A logon racing past authentication with the old incarnation must not
        // bind the new one.
        test_eq!(
            mgr.bind_for_ob(old_ob, id, old_gen, &css),
            Err(SessionError::NotFound)
        );
        test_eq!(mgr.get(id).unwrap().state, SessionState::LoggedOff);

        // Authorized operations bound to the old object/generation must leave
        // the new incarnation untouched even for a valid admin token.
        let new_token = mgr.bind_for_ob(9201, id, mgr.get(id).unwrap().generation, &admin).unwrap();
        test_eq!(
            mgr.lock_for_caller(old_ob, id, old_gen, &new_token, 9),
            Err(SessionError::NotFound)
        );
        test_eq!(
            mgr.logoff_for_caller(old_ob, id, old_gen, &new_token, 9),
            Err(SessionError::NotFound)
        );
        test_eq!(mgr.get(id).unwrap().state, SessionState::Active);
        test_true!(mgr.allows_token(&new_token));

        // Exact-instance lock works, and stale unlock cannot reactivate after
        // logoff + rebind.
        let current_gen = mgr.get(id).unwrap().generation;
        let old_epoch = mgr.get(id).unwrap().state_epoch;
        mgr.lock_for_caller(9201, id, current_gen, &new_token, 9).unwrap();
        test_eq!(mgr.get(id).unwrap().state, SessionState::Locked);
        // Locking revokes token authorization while preserving the same
        // incarnation for a password re-authenticated unlock.
        test_false!(mgr.allows_token(&new_token));
        test_eq!(
            mgr.apply_unlock_for_ob(old_ob, id, old_gen, old_epoch, "NeoDOS"),
            Err(SessionError::NotFound)
        );
        test_eq!(
            mgr.apply_unlock_for_ob(9201, id, current_gen, old_epoch, "amartinper"),
            Err(SessionError::NotActive)
        );
        // Stale authentication epoch must not undo a newer Lock (ABA).
        mgr.apply_unlock_for_ob(9201, id, current_gen, mgr.get(id).unwrap().state_epoch, "Administrator").unwrap();
        let epoch_before_relock = mgr.get(id).unwrap().state_epoch;
        mgr.lock_for_caller(9201, id, current_gen, &new_token, 9).unwrap();
        test_eq!(
            mgr.apply_unlock_for_ob(9201, id, current_gen, epoch_before_relock, "Administrator"),
            Err(SessionError::NotActive)
        );
        test_eq!(mgr.get(id).unwrap().state, SessionState::Locked);
        mgr.apply_unlock_for_ob(
            9201, id, current_gen, mgr.get(id).unwrap().state_epoch, "Administrator",
        ).unwrap();
        test_eq!(mgr.get(id).unwrap().state, SessionState::Active);
        test_true!(mgr.allows_token(&new_token));
        mgr.logoff_for_caller(9201, id, current_gen, &new_token, 9).unwrap();
        test_false!(mgr.allows_token(&new_token));
        test_eq!(
            mgr.apply_unlock_for_ob(9201, id, current_gen, epoch_before_relock, "NeoDOS"),
            Err(SessionError::NotFound)
        );
        mgr.remove_by_ob(9201);
    });

}
