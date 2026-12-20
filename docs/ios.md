# iOS builds

The feasibility spike checks selected Rust packages for iOS and builds the crypto packages in release mode. It does not produce an IPA or require an Apple Developer account or code signing.

## Tauri app structure

`apps/nova-control/src-tauri` builds the shared `nova_control_lib` from `src/lib.rs`; the desktop binary in `src/main.rs` calls its `run` entry point, which is also the Tauri mobile entry point. Desktop-only tray, avatar window, single-instance plugin and monitor handling are gated out on mobile. The shared configuration contains only the main window; `tauri.windows.conf.json`, `tauri.linux.conf.json` and `tauri.macos.conf.json` add the desktop avatar window, whose capability is limited to desktop platforms.

On mobile, state is stored in Tauri's app data directory and desktop widget/autostart controls are unavailable. `Info.ios.plist` supplies the microphone and local-network usage descriptions; iOS 16 or later is required, as configured in `tauri.conf.json`. The mobile UI includes safe-area and keyboard-aware layout, full-screen settings and notifications, a foreground notification badge, and touch hold-to-talk. iOS compilation and device behavior remain unverified; the iOS voice backend, pairing, and background notification limitations are addressed by later tasks.

## Background notifications

Without a paid Apple Developer account Nova cannot receive APNs pushes directly and iOS suspends it in the background. The optional self-hosted ntfy bridge sends visible pending attention notifications to the official ntfy iOS app instead. See [`deploy/ntfy/README.md`](../deploy/ntfy/README.md) for access control, Tailscale, upstream relay and subscription instructions.

Set all three core environment variables: `NOVA_NTFY_URL` (HTTP only, for example `http://127.0.0.1:2586` if ntfy listens locally, or the host's tailnet address), `NOVA_NTFY_TOPIC`, and `NOVA_NTFY_TOKEN` (a write-only bearer token). Leave all unset to disable publishing. HTTP exposes credentials and content unless protected by a trusted local connection or Tailscale; never log or commit the token. The `nova://notifications` click target is not handled by Nova yet.

## Connect the repository

1. Sign in to Codemagic and connect GitHub under your team integrations. Authorize the Codemagic GitHub app to access the private `Pablo-GNU/nova` repository; a repository owner may need to grant access.
2. In Codemagic, add an application, select GitHub and `Pablo-GNU/nova`, and use the repository's `codemagic.yaml` configuration. Ensure the branch you select contains that file.

## Run the spike

1. Open the application in Codemagic and choose **Start new build**.
2. Select the branch containing `codemagic.yaml` and the **iOS feasibility spike** (`ios-spike`) workflow, then start the build. The workflow has no automatic push trigger.
3. Open the completed build and find `spike.log` under build artifacts. It contains the full output of the `cargo check` step; the other steps' output is in the build log. If setup fails before the check starts, `spike.log` will not exist.

A successful build means both the iOS cargo check and the release build of `nova-pki` and `nova-pair` completed successfully. A failed build means at least one step failed: inspect the failed step's build log and, for check failures, `spike.log`. The release build exercises the iOS native crypto build, but does not by itself prove a final iOS app or IPA links or runs on a device.

## Build and install the unsigned IPA

1. In Codemagic, open the connected application and select **Start new build**. Choose the branch containing `codemagic.yaml` and the **iOS unsigned IPA** (`ios-ipa`) workflow. This workflow is manual and does not require Apple signing credentials.
2. Once the build succeeds, download `Nova.ipa` from the build artifacts. If it fails, inspect the build log and `ios-build.log` artifact. The Tauri app is a separate Cargo workspace; its `apps/nova-control/src-tauri/Cargo.lock` is tracked, but the iOS build does not enforce `--locked`.
3. On Windows, install iTunes and Apple Mobile Device support, then install Sideloadly. Connect the iPhone by USB and accept **Trust This Computer** on the phone. On iOS 16 or later, enable **Developer Mode** in Settings › Privacy & Security, following the restart prompt.
4. Open Sideloadly, select the connected iPhone, drag `Nova.ipa` into the IPA field, and sign in with your Apple ID when prompted. Start the installation and complete any authentication prompts.
5. On the iPhone, trust the developer profile in Settings › General › VPN & Device Management before opening Nova.

Codemagic may warn that no code signing certificates were found or show an empty signing identity override; these are expected for the unsigned build. Sideloadly signs the IPA during installation.

A free Apple ID signature expires after 7 days, so re-sign and reinstall the IPA as needed. Free accounts are also limited to 3 active sideloaded apps. No paid Apple Developer membership is required. The IPA and installation flow have not yet been verified on a device.
