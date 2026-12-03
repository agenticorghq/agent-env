---
name: mobile-vsa-code-push
description: Build and review mobile vertical slices and assess over-the-air release compatibility without publishing.
---

# mobile-vsa-code-push

Read the app framework, navigation, native modules, storage, release channels, and signing setup.
Trace the feature through UI, state, domain logic, and platform boundaries. Prefer existing patterns.
Test offline behavior, interrupted requests, accessibility, and relevant iOS/Android differences.
For an over-the-air update, identify the installed provider and its current supported workflow.
Separate JavaScript/assets changes from native dependency, permission, and binary changes.
Do not assume the historical CodePush service or any particular provider is configured or available.
Prepare compatibility checks, rollout/rollback criteria, and a release checklist. Never publish,
rotate credentials, or change production release channels without explicit authorization.
