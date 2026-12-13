use std::collections::HashSet;
use std::time::Duration;
use sxc_core::profiles::SharingProfile;
use sxc_core::protocol::ViewerQualityPreference;
use sxc_core::security::{generate_secret_key, parse_hex_32};
use sxc_session::{
    CaptureTarget, HostConfig, HostEvent, HostSession, ViewerConfig, ViewerEvent, ViewerSession,
};
use sxc_vpn::{derive_identity_from_secret, derive_public_key_bytes, VpnMode};

#[tokio::test]
async fn end_to_end_host_and_viewer_stream_video_and_audio_over_iroh() {
    let mut profile = SharingProfile::by_id("bandwidth_saver").unwrap();
    profile.fps = 30;

    let mut host = HostSession::start(HostConfig {
        peer_name: "E2E-Host".to_string(),
        room_name: "E2E-Sala".to_string(),
        password: "pass-e2e".to_string(),
        capture_target: CaptureTarget::Monitor(0),
        profile,
        force_backend: None,
        use_test_pattern: true,
        vpn_mode: VpnMode::LocalOnly,
        enable_lan_beacon: false,
        inject_test_audio: true,
        secret_key: None,
        allowed_friend_keys: None,
        avatar_png: None,
    })
    .await
    .expect("HostSession::start failed");

    let ticket = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match host.recv_event().await.expect("Host event channel closed") {
                HostEvent::RoomReady {
                    ticket,
                    virtual_ip,
                    encoder_info,
                } => {
                    println!("Host ready: vip={virtual_ip}, encoder={encoder_info}");
                    break ticket;
                }
                HostEvent::Error(e) => panic!("Host error: {e}"),
                _ => {}
            }
        }
    })
    .await
    .expect("Timed out waiting for HostEvent::RoomReady");

    let fake_avatar = vec![137u8, 80, 78, 71, 1, 2, 3, 4];
    let mut viewer = ViewerSession::connect(ViewerConfig {
        peer_name: "E2E-Viewer".to_string(),
        ticket,
        password: "pass-e2e".to_string(),
        vpn_mode: VpnMode::LocalOnly,
        enable_audio_playback: false,
        start_muted: false,
        avatar_png: Some(fake_avatar.clone()),
        secret_key: None,
        connect_timeout: None,
    })
    .await
    .expect("ViewerSession::connect failed");

    let mut saw_roster_with_avatar = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match viewer.recv_event().await.expect("Viewer channel closed") {
                ViewerEvent::Connected {
                    host_name,
                    virtual_ip,
                    encoder_info,
                    ..
                } => {
                    println!("Viewer connected to {host_name} ({virtual_ip}) using {encoder_info}");
                    break;
                }
                ViewerEvent::RosterUpdated(peers) => {
                    if peers
                        .iter()
                        .any(|p| p.peer_name == "E2E-Viewer" && p.avatar_png.as_ref() == Some(&fake_avatar))
                    {
                        saw_roster_with_avatar = true;
                    }
                }
                ViewerEvent::Disconnected(r) => panic!("Viewer disconnected early: {r}"),
                _ => {}
            }
        }
    })
    .await
    .expect("Timed out waiting for ViewerEvent::Connected");

    // Verify sustained streaming (> 1.5s, >= 10 decoded video frames, >= 25 audio packets,
    // and roster avatar + control-channel stability across multiple 500ms/1s ticks)
    let start_stream = tokio::time::Instant::now();
    let deadline = start_stream + Duration::from_secs(12);
    let mut last_seq = 0u64;
    let mut distinct_frames = 0u32;

    while tokio::time::Instant::now() < deadline {
        while let Some(ev) = viewer.try_recv_event() {
            match ev {
                ViewerEvent::RosterUpdated(peers) => {
                    if peers
                        .iter()
                        .any(|p| p.peer_name == "E2E-Viewer" && p.avatar_png.as_ref() == Some(&fake_avatar))
                    {
                        saw_roster_with_avatar = true;
                    }
                }
                ViewerEvent::Disconnected(reason) => {
                    panic!("Viewer disconnected unexpectedly during stream: {reason}");
                }
                _ => {}
            }
        }
        if let Some(frame) = viewer.latest_frame() {
            if frame.seq > last_seq {
                assert_eq!(frame.y_plane.len(), (frame.width * frame.height) as usize);
                assert_eq!(frame.uv_plane.len(), (frame.width * frame.height / 2) as usize);
                let rgba = frame.to_rgba();
                assert_eq!(rgba.len(), (frame.width * frame.height * 4) as usize);
                assert!(rgba.iter().any(|&b| b != 0 && b != 255));
                last_seq = frame.seq;
                distinct_frames += 1;
            }
        }
        if start_stream.elapsed() >= Duration::from_millis(1_600)
            && distinct_frames >= 10
            && viewer.decoded_audio_packet_count() >= 25
            && saw_roster_with_avatar
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert!(
        distinct_frames >= 10,
        "Expected >= 10 decoded video frames over sustained stream, got {distinct_frames}"
    );
    assert!(
        viewer.decoded_audio_packet_count() >= 25,
        "Expected >= 25 sustained audio packets without 1-2s cutout, got {}",
        viewer.decoded_audio_packet_count()
    );
    assert!(
        saw_roster_with_avatar,
        "Expected PeerRosterUpdate to include viewer nickname and avatar_png"
    );

    // Live profile switch test
    let new_profile = SharingProfile::by_id("balanced").unwrap();
    viewer.change_profile(new_profile).unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match host.recv_event().await.expect("Host channel closed") {
                HostEvent::ProfileUpdated(p) => {
                    assert_eq!(p.id, "balanced");
                    break;
                }
                HostEvent::Error(e) => panic!("Host error during profile switch: {e}"),
                _ => {}
            }
        }
    })
    .await
    .expect("Timed out waiting for live ProfileUpdated on host");

    viewer.stop().await;
    host.stop().await;
}

#[tokio::test]
async fn invite_only_and_per_viewer_quality_tier_switching() {
    let host_sk = [0x41u8; 32];
    let friend_sk = [0x42u8; 32];
    let stranger_sk = [0x43u8; 32];
    let (friend_pk_hex, _) = derive_identity_from_secret(&friend_sk);
    let friend_pk = parse_hex_32(&friend_pk_hex).unwrap();

    let mut allowed = HashSet::new();
    allowed.insert(friend_pk);

    let mut profile = SharingProfile::by_id("gaming_low_latency").unwrap();
    profile.fps = 30;

    let mut host = HostSession::start(HostConfig {
        peer_name: "InviteHost".to_string(),
        room_name: "InviteRoom".to_string(),
        password: "secret-session-token".to_string(),
        capture_target: CaptureTarget::Monitor(0),
        profile,
        force_backend: None,
        use_test_pattern: true,
        vpn_mode: VpnMode::LocalOnly,
        enable_lan_beacon: false,
        inject_test_audio: false,
        secret_key: Some(host_sk),
        allowed_friend_keys: Some(allowed),
        avatar_png: None,
    })
    .await
    .unwrap();

    let ticket = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match host.recv_event().await.unwrap() {
                HostEvent::RoomReady { ticket, .. } => break ticket,
                HostEvent::Error(e) => panic!("Host error: {e}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();

    // Uninvited stranger with valid room password must fail
    let mut stranger = ViewerSession::connect(ViewerConfig {
        peer_name: "Stranger".to_string(),
        ticket: ticket.clone(),
        password: "secret-session-token".to_string(),
        vpn_mode: VpnMode::LocalOnly,
        enable_audio_playback: false,
        start_muted: false,
        avatar_png: None,
        secret_key: Some(stranger_sk),
        connect_timeout: None,
    })
    .await
    .unwrap();
    let stranger_rejected = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match stranger.recv_event().await.unwrap() {
                ViewerEvent::Disconnected(reason) => break reason,
                ViewerEvent::Connected { .. } => panic!("Stranger must NOT connect"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(
        stranger_rejected.contains("negado") || stranger_rejected.contains("recusada"),
        "Unexpected rejection reason: {stranger_rejected}"
    );
    stranger.stop().await;

    // Invited friend connects cleanly
    let mut friend = ViewerSession::connect(ViewerConfig {
        peer_name: "Friend".to_string(),
        ticket,
        password: "secret-session-token".to_string(),
        vpn_mode: VpnMode::LocalOnly,
        enable_audio_playback: false,
        start_muted: false,
        avatar_png: None,
        secret_key: Some(friend_sk),
        connect_timeout: None,
    })
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match friend.recv_event().await.unwrap() {
                ViewerEvent::Connected { .. } => break,
                ViewerEvent::Disconnected(r) => panic!("Friend failed: {r}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();

    // Force Low quality tier on viewer and verify stats reflect "Eco 720p" + decoded frames keep arriving
    friend.set_quality_preference(ViewerQualityPreference::Low);
    let mut saw_eco_tier = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        while let Some(ev) = friend.try_recv_event() {
            if let ViewerEvent::StatsUpdated(st) = ev {
                if st.quality_tier.contains("Eco") && st.frames_received >= 2 {
                    saw_eco_tier = true;
                }
            }
        }
        if saw_eco_tier {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_eco_tier,
        "Expected viewer to switch to Eco 720p simulcast tier and decode frames"
    );

    friend.stop().await;
    host.stop().await;
}

#[tokio::test]
async fn host_self_watch_via_ephemeral_key_streams_and_revokes_cleanly() {
    let mut profile = SharingProfile::by_id("bandwidth_saver").unwrap();
    profile.fps = 30;
    let host_sk = [91u8; 32];
    let fake_host_avatar = vec![137u8, 80, 78, 71, 9, 8, 7, 6];

    let mut host = HostSession::start(HostConfig {
        peer_name: "SelfHost".to_string(),
        room_name: "SelfHost".to_string(),
        password: "self-watch-token".to_string(),
        capture_target: CaptureTarget::Monitor(0),
        profile,
        force_backend: None,
        use_test_pattern: true,
        vpn_mode: VpnMode::LocalOnly,
        enable_lan_beacon: false,
        inject_test_audio: false,
        secret_key: Some(host_sk),
        allowed_friend_keys: Some(HashSet::new()),
        avatar_png: Some(fake_host_avatar.clone()),
    })
    .await
    .unwrap();

    let ticket = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let HostEvent::RoomReady { ticket, .. } = host.recv_event().await.unwrap() {
                break ticket;
            }
        }
    })
    .await
    .unwrap();

    let eph_sk = generate_secret_key();
    let eph_pk = derive_public_key_bytes(&eph_sk);
    host.update_allowed_friends(HashSet::from([eph_pk]));

    let mut viewer = ViewerSession::connect(ViewerConfig {
        peer_name: "SelfHost".to_string(),
        ticket,
        password: "self-watch-token".to_string(),
        vpn_mode: VpnMode::LocalOnly,
        enable_audio_playback: false,
        start_muted: false,
        avatar_png: Some(fake_host_avatar.clone()),
        secret_key: Some(eph_sk),
        connect_timeout: None,
    })
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match viewer.recv_event().await.unwrap() {
                ViewerEvent::Connected {
                    host_name,
                    host_avatar_png,
                    ..
                } => {
                    assert_eq!(host_name, "SelfHost");
                    assert_eq!(host_avatar_png, Some(fake_host_avatar.clone()));
                    break;
                }
                ViewerEvent::Disconnected(r) => panic!("Self-watch viewer disconnected early: {r}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();

    let frame_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut got_frame = false;
    while tokio::time::Instant::now() < frame_deadline {
        if let Some(frame) = viewer.latest_frame() {
            if frame.width > 0 && frame.height > 0 && !frame.y_plane.is_empty() {
                got_frame = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(got_frame, "Expected decoded frame when host watches own live");

    host.update_allowed_friends(HashSet::new());
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            if let ViewerEvent::Disconnected(_) = viewer.recv_event().await.unwrap() {
                break;
            }
        }
    })
    .await
    .unwrap();

    viewer.stop().await;
    host.stop().await;
}

#[tokio::test]
async fn viewer_reconnects_cleanly_after_host_stops_and_restarts_stream() {
    let host_sk = [0x51u8; 32];
    let friend_sk = [0x52u8; 32];
    let (friend_pk_hex, _) = derive_identity_from_secret(&friend_sk);
    let friend_pk = parse_hex_32(&friend_pk_hex).unwrap();
    let allowed = HashSet::from([friend_pk]);
    let session_password = "reconnect-session-token".to_string();

    let mut profile = SharingProfile::by_id("bandwidth_saver").unwrap();
    profile.fps = 30;

    let mut host1 = HostSession::start(HostConfig {
        peer_name: "ReconnectHost".to_string(),
        room_name: "ReconnectHost".to_string(),
        password: session_password.clone(),
        capture_target: CaptureTarget::Monitor(0),
        profile: profile.clone(),
        force_backend: None,
        use_test_pattern: true,
        vpn_mode: VpnMode::LocalOnly,
        enable_lan_beacon: false,
        inject_test_audio: false,
        secret_key: Some(host_sk),
        allowed_friend_keys: Some(allowed.clone()),
        avatar_png: None,
    })
    .await
    .unwrap();

    let ticket1 = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match host1.recv_event().await.unwrap() {
                HostEvent::RoomReady { ticket, .. } => break ticket,
                HostEvent::Error(e) => panic!("Host1 error: {e}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();

    let mut viewer1 = ViewerSession::connect(ViewerConfig {
        peer_name: "ReconnectFriend".to_string(),
        ticket: ticket1,
        password: session_password.clone(),
        vpn_mode: VpnMode::LocalOnly,
        enable_audio_playback: false,
        start_muted: false,
        avatar_png: None,
        secret_key: Some(friend_sk),
        connect_timeout: Some(Duration::from_secs(6)),
    })
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match viewer1.recv_event().await.unwrap() {
                ViewerEvent::Connected { .. } => break,
                ViewerEvent::Disconnected(r) => panic!("Viewer1 failed: {r}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();

    let frame_deadline1 = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut got_frame1 = false;
    while tokio::time::Instant::now() < frame_deadline1 {
        if let Some(frame) = viewer1.latest_frame() {
            if frame.width > 0 && frame.height > 0 && !frame.y_plane.is_empty() {
                got_frame1 = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(got_frame1, "Expected decoded frame before host stopped");

    // Host stops stream -> viewer must receive a non-auth Disconnected event
    host1.stop().await;
    let disconnect_reason = tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            if let Some(ViewerEvent::Disconnected(reason)) = viewer1.recv_event().await {
                break reason;
            }
        }
    })
    .await
    .unwrap();
    assert!(
        !disconnect_reason.to_lowercase().contains("acesso negado"),
        "Expected host-stop disconnect reason, got: {disconnect_reason}"
    );
    viewer1.stop().await;

    // Host restarts stream with the same Ed25519 identity and session token
    let mut host2 = HostSession::start(HostConfig {
        peer_name: "ReconnectHost".to_string(),
        room_name: "ReconnectHost".to_string(),
        password: session_password.clone(),
        capture_target: CaptureTarget::Monitor(0),
        profile,
        force_backend: None,
        use_test_pattern: true,
        vpn_mode: VpnMode::LocalOnly,
        enable_lan_beacon: false,
        inject_test_audio: false,
        secret_key: Some(host_sk),
        allowed_friend_keys: Some(allowed),
        avatar_png: None,
    })
    .await
    .unwrap();

    let ticket2 = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match host2.recv_event().await.unwrap() {
                HostEvent::RoomReady { ticket, .. } => break ticket,
                HostEvent::Error(e) => panic!("Host2 error: {e}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();

    let mut viewer2 = ViewerSession::connect(ViewerConfig {
        peer_name: "ReconnectFriend".to_string(),
        ticket: ticket2,
        password: session_password,
        vpn_mode: VpnMode::LocalOnly,
        enable_audio_playback: false,
        start_muted: false,
        avatar_png: None,
        secret_key: Some(friend_sk),
        connect_timeout: Some(Duration::from_secs(6)),
    })
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match viewer2.recv_event().await.unwrap() {
                ViewerEvent::Connected { .. } => break,
                ViewerEvent::Disconnected(r) => panic!("Viewer2 reconnect failed: {r}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();

    let frame_deadline2 = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut got_frame2 = false;
    while tokio::time::Instant::now() < frame_deadline2 {
        if let Some(frame) = viewer2.latest_frame() {
            if frame.width > 0 && frame.height > 0 && !frame.y_plane.is_empty() {
                got_frame2 = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(got_frame2, "Expected decoded frame after host restarted");

    viewer2.stop().await;
    host2.stop().await;
}
