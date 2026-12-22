---
name: swiftui-engineering
description: "Use when building or reviewing SwiftUI apps, mainly macOS: view state, Observation, Swift concurrency errors, windows and scenes, menus and commands, AppKit bridging, SwiftData or slow views."
---

# SwiftUI engineering

## Read first

Deployment target, Swift language mode, strict concurrency and default actor isolation settings, and
packages. The deployment target decides which APIs exist: guard newer ones with `if #available`.
Check whether the project uses `@Observable` or `ObservableObject`, and stay with it inside a
feature.

## State ownership

| Situation | Use |
|---|---|
| Value owned by this view | `@State private var` |
| Reference model owned by this view | `@State` with `@Observable`; `@StateObject` with `ObservableObject` |
| Model owned elsewhere | a plain property; `@Bindable` if the view edits it. `@ObservedObject` for the older style |
| Child edits the parent's value | `@Binding` |
| App-wide dependency | `@Environment` |
| Small preference | `@AppStorage`. Never a secret |

- Creating a model inside `body`, or as a plain property of the view that owns it, resets it on
  redraw.
- `@State` takes its initial value once. To restart from a new input, change the view's `.id`.
- Store one source of truth and compute the rest.

## Views

- `body` is pure and cheap: no I/O, sorting of large arrays, or formatter creation.
- `ForEach` needs stable identity. `id: \.self` on changing data and `UUID()` made during render
  break animation and selection.
- An `if` around a modifier changes identity and drops state. Put the condition in the modifier's
  argument.
- Observation tracks what `body` reads. Read a property in the smallest view that needs it.
  `Self._printChanges()` shows why a view redrew.
- Use `List` or `Table` for large data; `LazyVStack` does not reuse rows the way they do.

## Concurrency

- UI state is `@MainActor`. Work is `async` in a service or actor and returns `Sendable` values.
- Use `.task(id:)`: it cancels when the view disappears or the input changes. A bare `Task {}` in
  `onAppear` does not.
- Check for cancellation after each await, and do not show `CancellationError` to the user.
- `@unchecked Sendable` and `nonisolated(unsafe)` silence the compiler, not the race. Each needs a
  comment that says what protects the data.

## macOS

- Declare `WindowGroup`, `Window`, `Settings` and `MenuBarExtra` as scenes. Each window has its own
  state: do not keep per-window selection in a global.
- Put commands in `.commands`, and route them to the active window with focused values. Give every
  action a menu item and a standard shortcut.
- Support `Table` sorting and selection, context menus, drag and drop, undo through `UndoManager`,
  and full keyboard navigation.
- Wrap AppKit with `NSViewRepresentable` only where SwiftUI cannot do it. In `updateNSView`, write
  only values that changed, or you create an update loop.
- In the sandbox, access to a user-chosen folder lasts until quit unless you store a security-scoped
  bookmark. Balance `startAccessingSecurityScopedResource` with `stop`.

## Verify

```sh
xcodebuild -scheme App -destination 'platform=macOS' test
```

Test models without views, using Swift Testing or the framework already in place. Run the app:
resize to the minimum, open two windows, use only the keyboard, turn on VoiceOver, switch
appearance. Profile with the SwiftUI instrument before optimizing. This needs a Mac with Xcode; if
there is none, say the code was not compiled.
