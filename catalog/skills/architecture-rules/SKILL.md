---
name: architecture-rules
description: Load when designing or coding parts of a system that require architectural consideration (new modules, packages, boundaries, abstractions, refactors) and when performing architecture or code reviews.
---

# Architecture Rules

## Intent

The architecture MUST optimize for:

- high cohesion,
- low unnecessary coupling,
- explicit boundaries,
- stable dependency direction,
- composability,
- encapsulated behavior,
- replaceability of volatile implementations,
- and a small blast radius for change.

These rules apply when creating, modifying, moving, or refactoring domains, modules, packages, services, workflows, features, components, or abstractions.

Apply the principles using the native idioms of the language and framework.

These rules are architectural guardrails. Use judgment, explain significant tradeoffs, and continue with justified decisions. Numeric thresholds alone MUST NOT block implementation.

## Language and Framework Independence

An architectural component may be expressed as:

- a module or package,
- a function or group of cohesive functions,
- a struct, record, enum, or class,
- a trait, interface, or function contract,
- a UI component or feature,
- a service or externally accessible API.

Choose the smallest construct that expresses the responsibility and boundary clearly.

| Concern | .NET / C# | Rust | TypeScript / Svelte |
| --- | --- | --- | --- |
| Logical organization | Feature folders, namespaces, projects | Modules, crates, workspace packages | Feature directories, modules, packages, routes |
| Behavioral contracts | Interfaces, delegates, public APIs | Traits, function signatures, public APIs | Interfaces, function types, exported APIs, component props |
| Encapsulation | Access modifiers, assembly boundaries | Private items, restricted visibility, public exports | Module exports, package entry points, component APIs |
| Composition | Constructor parameters, functions, delegates, DI registration | Parameters, structs, generics, enums, closures, trait objects | Parameters, objects, factories, props, callbacks, snippets |
| Implementation selection | Composition roots and framework registration | Explicit construction and application wiring | Explicit construction, application setup, framework integration |

Folders, namespaces, and naming conventions do not automatically enforce boundaries. Use language visibility, package exports, tooling, and review where appropriate.

Do not translate one ecosystem’s patterns mechanically into another.

## Domain Modules and Vertical Slices

Prefer organizing business functionality as:

`application → domain module → feature/use case`

For example:

```text
orders/
  create_order/
  cancel_order/
  get_order/
  domain/
  public_api/

billing/
  authorize_payment/
  issue_refund/
  domain/
  public_api/
```

This is a conceptual structure. Directory names and the number of files SHOULD follow the repository’s conventions and the feature’s complexity.

### Domain Modules

- A domain module groups a cohesive business capability and its related use cases.
- Choose boundaries from workflows, invariants, terminology, and ownership.
- A database table does not automatically define a domain module.
- Keep shared business rules and domain types inside the module that owns them.
- Give each module an intentional public API.
- Keep its persistence details, implementation helpers, and internal models private.
- Choose crate, project, package, service, and deployment boundaries separately.

### Vertical Slices

- A slice represents a concrete use case or user capability.
- Keep feature-specific request handling, validation, orchestration, persistence operations, response mapping, and tests close together.
- Reuse module-owned rules wherever multiple slices must preserve the same invariants.
- Scale the implementation to the problem. Simple slices may require only a function and a query.
- Introduce additional layers or abstractions when their responsibilities justify them.

### UI Features

- Group feature-specific components, state, validation, and API integration by domain and use case.
- Keep reusable visual primitives and design tokens in a shared UI foundation.
- Align frontend and backend terminology while allowing their internal structures to differ.
- Preserve framework-required routing conventions.
- In SvelteKit, keep routes in `src/routes` and extract feature modules when useful, for example under `src/lib/modules/<domain>/features/<feature>/`.
- Treat an end-to-end slice as one delivery responsibility while preserving browser, server, and service boundaries.

## Applying Coupling Metrics While Writing Code

Use metrics during design and implementation, not only during review.

Choose the architectural level before counting:

- domain modules,
- projects, crates, or packages,
- libraries,
- or services.

A logical domain module can be a meaningful unit inside one project or crate. A class, file, or UI component is not automatically a separate architectural unit.

Measure consistently at the selected level. Do not compare package-level counts with file-level counts.

For each relevant unit:

- Identify its direct dependencies.
- Identify its direct consumers.
- Note dependencies or consumers added by the change.
- Identify new cross-domain relationships.
- Evaluate the architectural consequences before implementation.

Count distinct units, not individual imports, symbols, method calls, or references. Multiple references to one unit count once.

Distinguish:

- source and package dependencies,
- logical module and contract dependencies,
- runtime communication between services.

Do not combine these graphs into one unexplained metric. Dependency inversion can improve source dependency direction while leaving a runtime interaction in place.

State whether counts include third-party packages and framework dependencies. Use the same convention throughout a comparison.

Estimates are sufficient when tooling is unavailable. Avoid false precision.

## Coupling Metrics

For a unit within the selected dependency graph:

- **Afferent Coupling (Ca):** Number of external units that directly depend on it.
- **Efferent Coupling (Ce):** Number of external units it directly depends on.
- **Instability (I):**

  `I = Ce / (Ca + Ce)`

Interpretation:

- `I = 0`: incoming dependencies exist, with no outgoing dependencies.
- `I = 1`: outgoing dependencies exist, with no incoming dependencies.
- If `Ca + Ce = 0`, report instability as undefined or not applicable.

“Stability” here means structural resistance to change due to dependents. It does not directly measure code quality, release frequency, runtime reliability, or implementation volatility.

Neither high nor low instability is inherently desirable. Interpret it according to the unit’s responsibility.

## Efferent Coupling

Minimize unnecessary dependencies and the knowledge they impose on a unit.

Use these thresholds as initial review prompts:

| Ce | Guidance |
| ---: | --- |
| 0–2 | Limited outgoing coupling |
| 3–5 | Usually manageable |
| 6–7 | Inspect responsibility and dependency breadth |
| 8–10 | Explain why the dependencies belong together |
| >10 | Review cohesion and decomposition before adding more |

- New units SHOULD target `Ce <= 5` where appropriate to their role.
- `Ce > 7` SHOULD receive an explicit architectural explanation.
- `Ce > 10` SHOULD trigger a design assessment before adding dependencies.
- Composition roots, adapters, and orchestration boundaries may legitimately require more dependencies.
- Calibrate thresholds to the repository’s architectural level and dependency conventions.

Before adding a dependency, consider:

- an existing capability or contract,
- responsibility relocation,
- dependency inversion,
- composition,
- a smaller public API,
- or decomposition along meaningful responsibilities.

Use events or messaging when their asynchronous semantics suit the workflow. Account for ordering, delivery, consistency, observability, and failure handling.

Do not split cohesive units or introduce messaging merely to improve Ce.

## Afferent Coupling

High Ca can be appropriate for:

- domain primitives,
- public contracts,
- shared protocols,
- platform interfaces,
- foundational libraries,
- reusable UI primitives.

The greater the number of consumers, the more carefully compatibility must be managed.

When modifying a high-Ca unit:

- Identify affected consumers.
- Evaluate the blast radius.
- Prefer compatible, additive changes where practical.
- Keep implementation details out of public contracts.
- Plan consumer migration for breaking changes.
- Be cautious about introducing volatile responsibilities.

Highly depended-upon components SHOULD remain narrow and intentional.

## Stable Dependency Direction

Source and module dependencies SHOULD generally point toward stable policies and contracts.

For example:

`provider adapter → consumer-owned capability contract`

Business rules SHOULD be protected from unnecessary knowledge of framework, persistence, transport, and provider details.

This does not require a fixed set of horizontal layers. Apply dependency direction within domain modules and across their public boundaries.

### Potential Stability Inversions

Within a consistently measured source or module graph, this is a review heuristic:

`I(source) + 0.30 < I(target)`

For example:

`OrderPolicy (I=0.15) → ProviderAdapter (I=0.80)`

When this occurs:

1. Identify the dependency and its responsibilities.
2. Check whether stable policy is acquiring knowledge of volatile details.
3. Consider a smaller contract, responsibility relocation, or dependency inversion.
4. Explain the chosen tradeoff when the consequence is significant.

The numeric difference is evidence to investigate, not proof of a design defect.

Also inspect actual volatility. Dependency counts alone cannot reveal how often a provider API or business rule changes.

## Dependency Inversion

When stable behavior requires a volatile implementation, define the required capability at an appropriate consumer-owned boundary.

For example:

```text
CheckoutUseCase → PaymentAuthorization contract
ProviderAdapter → PaymentAuthorization contract
Application composition → CheckoutUseCase + ProviderAdapter
```

The contract may be:

- a C# interface or delegate,
- a Rust trait or function parameter,
- a TypeScript interface or function type,
- or another small, explicit API.

Keep the contract with the application or domain module that owns the requirement. Pure domain logic does not need to own infrastructure contracts merely because it is central.

The application’s composition code selects and connects implementations.

Dependency inversion is useful for isolating databases, external APIs, storage, messaging, clocks, and other volatile or environment-specific behavior.

Create the abstraction when it protects a meaningful boundary. A simple, stable implementation may remain concrete.

## Composability and Behavioral Encapsulation

Build workflows from cohesive capabilities when this improves understanding and independent evolution.

For example:

`validate order + calculate price + reserve inventory + authorize payment → place order`

Each capability SHOULD own its relevant rules. The workflow coordinates their interaction, ordering, and failure handling.

A capability may be a function, method, module API, or component. It does not require a dedicated class or interface.

### Protect Invariants

Expose operations that preserve the rules owned by the component.

Valid approaches include:

- `order.cancel(reason)` for an encapsulated object,
- `cancel_order(order, reason) -> Result<UpdatedOrder, Error>` for a functional transition,
- a command or module API that validates and applies the operation.

Choose the approach that fits the language and data model.

Callers SHOULD NOT have to reconstruct invariants by manipulating several internal fields.

Plain data records, DTOs, immutable values, and read models are appropriate when their purpose is data transfer or representation.

### Keep Implementation Details Private

Consumers SHOULD depend on intentional capabilities and contracts.

Keep internal persistence structures, provider-specific types, implementation helpers, and private state behind their owning boundary.

Expose implementation-specific types only when that coupling is deliberate and useful.

## Substitutability and Replaceability

Introduce a stable capability boundary when implementations are meaningfully volatile, environment-specific, or expected to vary.

A replacement must preserve the consumer’s required behavior, including relevant:

- input and output semantics,
- errors,
- ordering,
- cancellation,
- consistency,
- and operational guarantees.

Matching a type signature alone does not establish substitutability.

Do not introduce interfaces, traits, wrappers, factories, or providers solely because an implementation could theoretically change.

Prefer abstractions that isolate real volatility or establish useful ownership boundaries.

## Composition and Explicit Dependencies

Prefer composition and delegation when assembling behavior.

Use inheritance only when the language supports it and a genuine substitutable relationship makes the design clearer.

Make required collaborators discoverable through:

- construction,
- function parameters,
- explicit application wiring,
- component props and callbacks,
- or documented framework integration points.

Avoid hidden dependencies through mutable global state, service locators, unexplained ambient state, and runtime lookup.

Framework dependency injection, request contexts, Svelte context, and lifecycle hooks are acceptable when their scope and ownership are explicit.

Keep request-specific and user-specific server state isolated to the request or an appropriate external store.

## Circular Dependencies

Do not introduce cycles between domain modules, projects, crates, packages, or other declared source dependency boundaries.

When a change would create a cycle:

1. Identify the ownership problem.
2. Relocate the responsibility or contract.
3. Introduce a higher-level coordinator when appropriate.
4. Keep the resulting dependency direction explicit.

Do not conceal a cycle with dynamic imports, runtime lookup, service locators, or reflection.

Evaluate runtime interactions separately. Request/response traffic or event exchange does not automatically imply a source dependency cycle, but circular waits, synchronous call cycles, and uncontrolled event feedback require correction.

## Cross-Domain Boundaries

Every new cross-domain dependency SHOULD be an intentional architectural decision.

Use the smallest public capability or contract required.

Do not reach into another domain’s private:

- persistence models,
- repositories,
- implementation services,
- helper modules,
- or internal state.

Cross-domain communication may use in-process APIs, commands, HTTP APIs, events, or messages. Choose the mechanism according to the workflow and deployment model.

Keep business rules with their owning domain. Shared infrastructure does not imply shared ownership of business behavior.

## Frontend and Server Boundaries

Apply the same cohesion and dependency rules to frontend code.

- Keep feature behavior close to its components and state.
- Keep presentation primitives independent of unrelated business domains.
- Give shared state a clear owner, lifetime, and public API.
- Use props, callbacks, snippets, and context according to their intended scope.
- Use Svelte derived state for computed values and effects for synchronization with external systems.
- Keep secrets and privileged operations in server-only code.
- Enforce authorization and authoritative validation at the backend boundary that owns the operation.
- Treat client validation as user feedback, with server enforcement retained.
- Validate untrusted runtime inputs. TypeScript types alone do not validate network data.
- Define serialization and error contracts explicitly across C#, Rust, and TypeScript boundaries.

## Responsibility and API Design

Behavior that changes for the same reason SHOULD usually live together.

Separate behavior with independent responsibilities when the separation creates a useful boundary.

A component SHOULD:

- have a clear responsibility,
- expose a small, intentional API,
- protect its invariants,
- minimize knowledge of unrelated collaborators,
- be understandable in isolation,
- support meaningful verification,
- and permit substitution when that provides architectural value.

Shared code MUST represent a coherent concept. Keep generic utility collections from accumulating unrelated business rules.

Decomposition SHOULD preserve readable workflows. Avoid fragments that merely relocate individual lines behind additional indirection.

## Change-Time Architecture Check

Before introducing a dependency or architectural relationship, consider:

1. What architectural units and dependency graph are involved?
2. Does the change increase Ce or affect a high-Ca contract?
3. Does it cross a domain boundary?
4. Does it create a source dependency cycle or a problematic runtime cycle?
5. Does stable behavior acquire knowledge of volatile details?
6. Is the dependency on an intentional public capability?
7. Does the responsibility belong in another module?
8. Is there an existing contract or capability to reuse?
9. Is synchronous interaction required by the workflow?
10. Would a proposed event or message introduce additional consistency or failure concerns?
11. Does decomposition improve cohesion and readability?
12. Is an abstraction protecting a real boundary?
13. Are business invariants preserved by their owner?
14. Is orchestration absorbing the internal rules of its collaborators?
15. Are browser, server, and external-service boundaries preserved?
16. What consumers and tests are affected?

For a significant stability inversion, `Ce > 7`, or a new cross-domain dependency, the agent SHOULD explain the architectural consequence and chosen approach before implementing it.

If the proposal creates a prohibited dependency cycle, revise the design to remove it.

These checks are part of implementation judgment and do not automatically require a separate approval step.

## Interpreting Instability by Role

Use role-based expectations rather than universal target values:

| Role | Interpretation |
| --- | --- |
| Shared contracts and primitives | Often have many consumers and few dependencies |
| Domain modules | Depend on the scope and ownership of their business capabilities |
| Feature handlers and workflows | May legitimately coordinate several capabilities |
| Provider adapters | Depend on both application contracts and external libraries |
| Composition roots | Intentionally know about concrete implementations |
| UI routes and application entry points | Often have many outgoing dependencies and few consumers |
| Shared UI primitives | May have many consumers and require careful compatibility |

Do not assume all frontend code is highly unstable or all domain code has low instability.

Use observed dependencies, actual responsibilities, and implementation volatility together.

## Architecture Smells

During implementation and review, identify:

- dependency breadth inconsistent with the component’s responsibility,
- high-Ca components accumulating volatile behavior,
- source dependency cycles,
- uncontrolled runtime feedback or circular waits,
- private implementation details crossing domain boundaries,
- business rules duplicated across slices,
- shared modules accumulating unrelated responsibilities,
- unnecessary synchronous service dependencies,
- orchestrators absorbing collaborators’ business rules,
- abstractions leaking provider or persistence details,
- callers reconstructing invariants through internal state manipulation,
- hidden dependencies and unclear state ownership,
- fragmented capabilities that obscure the workflow,
- UI primitives depending on unrelated business features,
- server-only concerns leaking into browser code,
- and replacements requiring widespread consumer changes.

Explain the practical consequence and a proportionate improvement.

## Architectural Priorities

When tradeoffs exist, prioritize:

1. Correct domain ownership and boundaries.
2. High cohesion.
3. Acyclic source dependency direction.
4. Protection of stable policy from volatile details.
5. Low unnecessary coupling.
6. Composable, encapsulated behavior.
7. Explicit contracts and dependencies.
8. Replaceability where it provides real value.
9. Small blast radius and manageable migrations.
10. Numeric coupling targets.

Build cohesive domain modules containing meaningful vertical slices.

Express boundaries through the language’s native constructs.

Keep dependencies intentional, contracts focused, and implementation details owned.

Use metrics to reveal architectural questions and guide judgment.
