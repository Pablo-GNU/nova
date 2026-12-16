use nova_control_app::{avatar_auto_open, avatar_geometry, AvatarEvent, AvatarState, Rect};

#[test]
fn avatar_tracks_streams_and_unread_pushes() {
    let mut state = AvatarState::default();
    assert_eq!(state.label(), "idle");
    state.apply(AvatarEvent::ChatStarted("a"));
    assert_eq!(state.label(), "thinking");
    state.apply(AvatarEvent::Delta("a"));
    assert_eq!(state.label(), "speaking");
    state.apply(AvatarEvent::Finished("a"));
    assert_eq!(state.label(), "idle");
    state.apply(AvatarEvent::PushDelta("p"));
    assert_eq!(state.label(), "speaking");
    state.apply(AvatarEvent::PushFinished {
        id: "p",
        hidden: true,
    });
    assert_eq!(state.label(), "attention");
    state.apply(AvatarEvent::ChatStarted("a"));
    assert_eq!(state.label(), "thinking");
    state.apply(AvatarEvent::Finished("a"));
    assert_eq!(state.label(), "attention");
    state.apply(AvatarEvent::Read);
    assert_eq!(state.label(), "idle");
    state.apply(AvatarEvent::PushFinished {
        id: "p",
        hidden: false,
    });
    assert_eq!(state.label(), "idle");
}

#[test]
fn overlapping_reply_and_push_remain_active_until_both_finish() {
    let mut state = AvatarState::default();
    state.apply(AvatarEvent::ChatStarted("same"));
    state.apply(AvatarEvent::Delta("same"));
    state.apply(AvatarEvent::PushDelta("same"));
    state.apply(AvatarEvent::PushFinished {
        id: "same",
        hidden: true,
    });
    assert_eq!(state.label(), "speaking");
    state.apply(AvatarEvent::Finished("same"));
    assert_eq!(state.label(), "attention");
    state.apply(AvatarEvent::Read);
    state.apply(AvatarEvent::ChatStarted("a"));
    state.apply(AvatarEvent::ChatStarted("b"));
    state.apply(AvatarEvent::Delta("a"));
    state.apply(AvatarEvent::Finished("a"));
    assert_eq!(state.label(), "thinking");
    state.apply(AvatarEvent::Finished("b"));
    assert_eq!(state.label(), "idle");
}

#[test]
fn pushes_do_not_interrupt_active_users_or_accessibility_preferences() {
    assert!(avatar_auto_open(false, false));
    assert!(!avatar_auto_open(true, false));
    assert!(!avatar_auto_open(false, true));
    assert!(!avatar_auto_open(true, true));
}

#[test]
fn bubble_geometry_stays_inside_monitor_and_keeps_avatar_anchored() {
    let monitor = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    for avatar in [
        Rect {
            x: 1740,
            y: 880,
            width: 180,
            height: 200,
        },
        Rect {
            x: 0,
            y: 0,
            width: 180,
            height: 200,
        },
    ] {
        let bubble = avatar_geometry(avatar, monitor);
        assert!(bubble.x >= monitor.x && bubble.y >= monitor.y);
        assert!(bubble.x + bubble.width <= monitor.x + monitor.width);
        assert!(bubble.y + bubble.height <= monitor.y + monitor.height);
        assert!(bubble.x <= avatar.x && bubble.x + bubble.width >= avatar.x + avatar.width);
        assert!(bubble.y <= avatar.y && bubble.y + bubble.height >= avatar.y + avatar.height);
        assert_eq!((bubble.width, bubble.height), (380, 360));
    }
}
