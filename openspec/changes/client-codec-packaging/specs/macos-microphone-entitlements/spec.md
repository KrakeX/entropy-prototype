# Delta for macOS Microphone Entitlements

## ADDED Requirements

### Requirement: Entitlements File Present With Required Keys

`src-tauri/Entitlements.plist` MUST exist and declare `com.apple.security.device.audio-input` (true), plus WebView `com.apple.security.cs.allow-jit` and `com.apple.security.cs.allow-unsigned-executable-memory`.

#### Scenario: Entitlements file contains audio-input key

- GIVEN `src-tauri/Entitlements.plist`
- WHEN parsed as a plist
- THEN `com.apple.security.device.audio-input` is present and `true`
- (Automated — static file/plist parse test)

#### Scenario: WebView entitlements present

- GIVEN the same file
- WHEN parsed
- THEN `allow-jit` and `allow-unsigned-executable-memory` are both present and `true`
- (Automated — static file/plist parse test)

### Requirement: Bundle Config References Entitlements

`tauri.conf.json` MUST set `bundle.macOS.entitlements` to `Entitlements.plist` and MUST set `bundle.macOS.minimumSystemVersion`.

#### Scenario: Entitlements path wired

- GIVEN `tauri.conf.json`
- WHEN parsed
- THEN `bundle.macOS.entitlements` points to `Entitlements.plist`
- (Automated — JSON static check)

#### Scenario: Minimum system version set

- GIVEN `tauri.conf.json`
- WHEN parsed
- THEN `bundle.macOS.minimumSystemVersion` is a non-empty version string
- (Automated — JSON static check)

### Requirement: Microphone Usage Description Configured

The system MUST configure `NSMicrophoneUsageDescription` with a non-empty, user-facing string, and it MUST appear in the built bundle's `Info.plist`.

#### Scenario: Config declares usage string

- GIVEN `tauri.conf.json`
- WHEN parsed
- THEN a non-empty `NSMicrophoneUsageDescription` is configured
- (Automated — static check)

#### Scenario: Built bundle carries the key

- GIVEN an unsigned `tauri build` output `.app`
- WHEN its `Info.plist` is inspected
- THEN `NSMicrophoneUsageDescription` is present with the configured string
- (Automated — build artifact inspection; does not require signing)

### Requirement: Microphone Capture Succeeds Under Hardened Runtime

On a code-signed build, the entitlement MUST cause TCC to grant microphone access — the app MUST NOT silently fail to prompt or silently capture no audio.

#### Scenario: Signed build prompts and captures

- GIVEN a code-signed build of the app with `Entitlements.plist` applied
- WHEN the app is launched and starts voice capture for the first time
- THEN the OS displays a microphone permission prompt, and once granted, `cpal` capture returns real (non-silent) audio
- (MANUAL ONLY — requires a signed macOS build; not automatable in this repo/CI; per proposal risk table this is a release-gate manual QA step, not a unit test)

#### Scenario: Missing entitlement reproduces the defect (regression baseline)

- GIVEN a code-signed build WITHOUT `com.apple.security.device.audio-input`
- WHEN voice capture starts
- THEN no permission prompt appears and captured audio is silence
- (MANUAL ONLY — requires a signed macOS build; documents the defect being fixed, verified once on the first signed build)
