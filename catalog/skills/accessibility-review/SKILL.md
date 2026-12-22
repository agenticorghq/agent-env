---
name: accessibility-review
description: "Use when reviewing or testing an interface for accessibility: WCAG conformance, keyboard access, focus, screen readers, contrast, zoom, motion, or accessible names on web, mobile or desktop."
---

# Accessibility review

Target WCAG 2.2 level AA unless the project states another. Automated tools find only part of the
problems, so passing one is a start, not a result.

## Method

1. Pick the main tasks a user comes to do. Review tasks, not isolated screens.
2. Run an automated pass: axe on the web, Accessibility Inspector on Apple platforms, Accessibility
   Scanner on Android.
3. Complete each task with the keyboard only (or switch or full keyboard access on mobile).
4. Complete it with a screen reader: VoiceOver with Safari, NVDA with Firefox or Chrome, TalkBack on
   Android.
5. Repeat at 200% text and at 320 CSS px wide, with reduced motion, and with increased contrast or
   forced colors.

If a step cannot be run here, list it as not tested. Do not infer its result from source code.

## Checks

| Area | Pass condition |
|---|---|
| Name, role, value | Every control announces a name that contains its visible text, its role and its state |
| Keyboard | Everything operable; order follows the visual order; no trap; Escape closes overlays |
| Focus | Always visible, 3:1 against its surroundings, and not hidden behind sticky bars |
| Focus movement | Goes into a dialog, returns to the trigger, and is not lost when an item is deleted |
| Contrast | Text 4.5:1, large text 3:1, control borders and meaningful icons 3:1, in each theme and state |
| Color | Never the only signal for an error, status or link in text |
| Forms | Persistent label; error identified in text, linked to the field, and announced |
| Status messages | Announced without moving focus |
| Targets | At least 24 by 24 CSS px, or enough spacing. Aim for 44 pt on iOS and 48 dp on Android |
| Gestures | Dragging, swiping and shaking have a single-tap alternative |
| Images and media | Alternative text by purpose, empty for decoration; captions on video |
| Sign-in | No puzzle or memory test without an alternative; paste and password managers work |

## Common mistakes

- `aria-label` on a `div` or `span` without a role is ignored by many screen readers.
- `role="button"` adds no keyboard behavior.
- `aria-hidden="true"` on something focusable creates a silent stop.
- A live region inserted together with its text is often not announced. Render the region first.
- Positive `tabindex` and `outline: none` are almost always defects.

## Report

For each finding: the task it blocks, who is affected, steps to reproduce, the WCAG criterion, and
the fix in code. Order by impact on the task: blocked, hard, annoying. Separate confirmed findings
from automated output nobody checked, and end with what was not tested.
