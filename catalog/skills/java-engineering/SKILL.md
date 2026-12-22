---
name: java-engineering
description: "Use when writing or reviewing Java on the server: Spring Boot services, Spring Data JPA or Hibernate, transactions, virtual threads, server builds with Maven or Gradle, JUnit tests, or Java and Spring Boot upgrades."
---

# Java engineering

## Read first

- `pom.xml` or `build.gradle(.kts)`, `gradle/libs.versions.toml` and the wrapper: Java release,
  Spring Boot version, plugins. Build with `./mvnw` or `./gradlew` when the project has a wrapper.
- One existing controller, service and test. Match their layering and whether the project uses
  Lombok, MapStruct or records.

Checked December 2026: Java 25 is the current LTS. Spring Boot 4.2 is current. 4.1 is supported
until July 2027, 4.0 until the end of 2026, and 3.5 left open-source support in June 2026. Start new
services on 4.2, not 3.x. Look up the latest patch at `start.spring.io` or Maven Central, and let
the Boot BOM set library versions.

## Spring Boot 4 names

Code written from memory is usually 3.x. In 4.x:

| 3.x | 4.x |
|---|---|
| `spring-boot-starter-web` | `spring-boot-starter-webmvc` |
| `spring-boot-starter-oauth2-*` | `spring-boot-starter-security-oauth2-*` |
| `flyway-core`, `liquibase-core` alone | `spring-boot-starter-flyway`, `spring-boot-starter-liquibase` |
| `spring-boot-starter-test` | the `-test` starter of each technology, such as `spring-boot-starter-webmvc-test` |
| `com.fasterxml.jackson.databind` | `tools.jackson.databind`; annotations stay in `com.fasterxml.jackson.annotation` |
| `ObjectMapper` bean | `JsonMapper` bean |
| `@MockBean`, `@SpyBean` | `@MockitoBean`, `@MockitoSpyBean` |
| `RestClient.Builder` from the web starter | `spring-boot-starter-restclient` |
| `TestRestTemplate` from `@SpringBootTest` | `RestTestClient` with `@AutoConfigureRestTestClient` |

On an existing 3.x project keep the 3.x names, and mention that it is out of support. Upgrading is a
separate change.

## Transactions

- `@Transactional` works through a proxy: calling it from the same class does nothing, and private
  methods are ignored.
- It rolls back on unchecked exceptions only. For checked ones set `rollbackFor`. Catching the
  exception inside commits.
- Put it on the service method that owns the unit of work, with `readOnly = true` for reads.
- No HTTP calls inside a transaction. They hold a pooled connection for the length of the call.
- Publish side effects with `@TransactionalEventListener` (after commit). Database writes in that
  listener need `REQUIRES_NEW`. An event that must survive a crash needs an outbox table.

## JPA

- Set `spring.jpa.open-in-view=false` and `ddl-auto=validate`. Migrations own the schema.
- `@ManyToOne` and `@OneToOne` are eager by default: set `fetch = LAZY`.
- Fix N+1 with a fetch join, `@EntityGraph` or a DTO projection. Turn on SQL logging in one test and
  count the statements.
- A fetch join on a collection plus paging loads everything and pages in memory. Page the IDs first,
  then fetch by ID.
- `save()` on an entity with an assigned ID runs a select first. Implement `Persistable` or use a
  generated ID.
- `@Modifying` queries bypass the persistence context: use `clearAutomatically` if the entity is
  read again. Use the row count for conditional updates.
- Use `@Version` where users edit the same row. Base entity `equals` and `hashCode` on the ID, not
  on all fields. No Lombok `@Data` on entities.
- Return records from controllers, never entities.

## HTTP and concurrency

- Clients: `RestClient` or an `@HttpExchange` interface, built from the injected
  `RestClient.Builder`. Set timeouts; the defaults can wait forever:
  `spring.http.clients.connect-timeout` and `read-timeout` (Boot 4), or a configured request
  factory.
- `spring.threads.virtual.enabled=true` suits blocking services. The database pool then becomes the
  limit, so bound concurrency in front of it. Do not pool virtual threads. Before Java 24, blocking
  inside `synchronized` pins the carrier thread.
- `@Async` swallows exceptions from `void` methods and has the same proxy limits. Give it a named,
  bounded executor that drains on shutdown.
- Beans are singletons: no mutable fields.

## API

- Validate with `@Valid` on the body, including nested elements. Return `ProblemDetail` from a
  `@RestControllerAdvice`.
- Deny by default: `anyRequest().authenticated()`, with exceptions listed. Disable CSRF only for
  stateless token APIs.
- Bind config to a `@ConfigurationProperties` record with `@Validated`.

## Code

Constructor injection with final fields. Records for data, sealed types with exhaustive `switch` for
alternatives. `Optional` as a return type only. `BigDecimal` from strings, compared with
`compareTo`. `Instant` for timestamps.

## Verify

```sh
./mvnw -B verify          # or ./gradlew build
./mvnw dependency:tree    # after dependency changes
```

- Test repositories against the real engine with Testcontainers and `@ServiceConnection`, or a local
  instance where Docker is not available. H2 accepts SQL that PostgreSQL rejects and the reverse.
- Prefer narrow slices (`@WebMvcTest`, `@DataJpaTest`) plus one `@SpringBootTest` per main flow.
  `@DataJpaTest` keeps a `@ServiceConnection` container but replaces a database set by
  `spring.datasource.url` with an embedded one: for a local instance add
  `@AutoConfigureTestDatabase(replace = Replace.NONE)`.
- Start the application once: wiring and property errors appear only there.

Report which tests ran on a real database, and the Boot and Java versions used.
