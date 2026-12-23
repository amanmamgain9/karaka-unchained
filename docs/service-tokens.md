# Service tokens

The contract between Karaka and an application's server for calls they make
to each other: short-lived, purpose-scoped ES256 tokens, and the user grant
a token may carry. Karaka defines it; Karaka's runtime implements it in
Rust, and Karaka's TypeScript SDK will implement it for applications, so an
application uses it the way it uses any vendor's auth, without owning the
format.

Status: **spec, decided**. The Rust side is being built (steps A–C, port-notes). Play This Life's
current tokens (`founder-game-todo/server/agents/access/service-auth.ts`)
are the starting point; they don't need to keep working.

## Parties and what each owns

- **Karaka** owns the format, the purposes, the claims, the checks and
  their error codes, and the SDK that applies them.
  *Why: one implementation on the platform side. Today the app owns it and
  Karaka's plugins import it from the app's tree (port-notes, "Service
  tokens between the app and Karaka").*
- **An application** configures: its application id, its deployment of
  Karaka (the Karaka id it talks to), its signing key and key id, and
  Karaka's public keys.
- **A Karaka deployment** configures: its Karaka id, its signing key and key
  id, and each application's id and public keys.
- **Each deployment is its own party**: staging and production, of Karaka
  or of an application, each have their own `karakaId` or
  `applicationId` and their own key pair. This is required, not advised.
  *Why: the signature binds the key, so separate keys are what isolate
  deployments; no claim names a deployment.*

**Purposes are fixed by Karaka**, not declared by applications. Each purpose
is a call Karaka makes or accepts, so the set is Karaka's code; an app
can't add a purpose Karaka doesn't call or serve.
*Why: a purpose is a capability boundary; letting configuration invent
them would let a typo create one nobody checks.*

| Purpose | Direction | Endpoint | May carry a grant |
| --- | --- | --- | --- |
| `tools` | Karaka → app | the app's MCP tool endpoint, and its image endpoint ("Images") | yes |
| `approvals` | Karaka → app | the app's approval callback | yes |
| `admission` | Karaka → app | the app's admission endpoint | no |
| `usage` | Karaka → app | the app's usage endpoint | no |
| `assessment-work` | app → Karaka | Karaka's assessment work stream (`/v1/assessment-work`) | no |
| `delegated-access` | app → Karaka | Karaka's delegated-access routes (`/v1/delegated-access`) | no |
| `health` | app → Karaka | Karaka's storage health check (`/v1/health`) | no |
| `chats` | app → Karaka | Karaka's chat API (application-http's `/v1` routes) | no |

## The token

A compact JWS, `Authorization: Bearer <token>` on every call, in both
directions.

**Header**

| Field | Value |
| --- | --- |
| `alg` | `ES256`, only. |
| `typ` | `karaka-service+jwt`. |
| `kid` | The signer's key id; required, and must name a key the verifier configured. |

No other header field is read; `jku`, `x5u`, `jwk` and `x5c` are refused if
present. *Why: keys come only from local configuration (RFC 8725 §3.10).*

**Claims**

| Claim | Value |
| --- | --- |
| `iss` | The signer: `karaka:<karakaId>` or `app:<applicationId>`. |
| `sub` | Equal to `iss`. |
| `aud` | The recipient and the purpose: `app:<applicationId>:<purpose>` or `karaka:<karakaId>:<purpose>`. One string. |
| `purpose` | The purpose, again, as its own claim. |
| `iat`, `exp` | Seconds since the epoch; `0 < exp − iat ≤ 60`. |
| `jti` | A random UUID (v4), unique per token. |
| `grant` | Only for `tools` and `approvals`: the user grant, below. |

*Why the purpose is in `aud` and in `purpose`: the audience check alone stops
a token minted for one endpoint from opening another, even in a verifier
that forgets the purpose check; the separate claim keeps logs readable.*

**Lifetime and clock skew.** 60 seconds at most. A signer signs a fresh
token, with a new `jti`, `iat` and `exp`, for every attempt, retries
included, and never sends one twice: the verifier's replay cache refuses
a repeat. A verifier allows 10 seconds of skew: `iat` up to 10 s in the
future, `exp` up to 10 s in the past, both bounds inclusive. *Why: the token travels one hop, so
it only needs to outlive a request; 10 s covers ordinary NTP drift without
doubling the window.*

**Size.** A token over 12,000 bytes is refused before it is parsed. *Why:
the grant makes it larger than a bare token; the limit bounds parsing work.*

## The user grant

A token for `tools` or `approvals` may carry `grant`: proof that the call
serves one user's request in one chat, issued by the application itself,
which Karaka holds and hands back but can't forge.

- **Issued** by the application when it admits a message (the admission
  response), signed with the application's key.
- **Format**: a compact JWS, `typ: karaka-grant+jwt`, `iss` and `aud` both
  `app:<applicationId>`, `purpose: grant`, `iat`, `exp` (at most 900 s),
  `jti`, and the delegation:
  `{ "tenantId", "userId", "chatId", "requestId" }`, all non-empty strings.
- **Carried** by Karaka unopened, as the `grant` claim's string value, on
  each `tools` or `approvals` call the request's turn makes, until it
  expires; then the turn's application tools fail (`This chat request no
  longer has tool access. Send a new message.`).
- **Verified** by the application on each call: its own signature and
  expiry, then that the call's identity (`_meta.karaka`: tenant, user,
  chat) equals the grant's, and that the tool is one an interactive chat
  may call. A call without a grant is background work, allowed only the
  tools its worker identity's role may call.

*Why a grant the app signs, not identity Karaka asserts: a compromised
Karaka can then act only for chats the app already granted, within the
grant's lifetime, never as an arbitrary user. This is Play This Life's
current design (`tokens.ts`' tool grant inside `delegation`), kept.*

## Images

An application that stores its users' photos answers two calls at one URL,
the `attachment-application` row's `url`. Karaka stores no photo: a prompt
part `{ "type": "image", "attachmentId" }` names the application's id, the
chat's log keeps what the lookup says of it, and its bytes are read before
each model call.

Each call is a `POST` with `Content-Type: application/json` and a fresh
`tools` token that always carries a grant: the newest one of the chat still
good, which may be for an earlier message than the one being answered.
*Why the `tools` purpose: this is what a tool call is, the application's
data read for one user's chat under that user's grant, so it takes no new
key, claim or check.*

**Look photos up**, once per message that has any, before it is accepted:

```json
{ "method": "imageLookup",
  "body": { "chatId": "…", "ids": ["…"],
            "limits": { "maxBytes": 7500000, "maxDimension": 8000 } } }
```

`200` with one entry per id, in the order of `ids`, which may repeat one:

```json
{ "images": [{ "attachmentId": "…", "mediaType": "image/jpeg",
               "bytes": 123456, "width": 1600, "height": 1200,
               "name": "…" }] }
```

`attachmentId` is the id asked for. `mediaType` is `image/png`,
`image/jpeg`, `image/webp` or `image/gif`. `bytes`, `width` and `height`
are above 0 and describe the copy `imageRead` will send, so an application
may keep a smaller copy that fits `limits` and answer for that one. `name`
is optional, and never `null`. Karaka drops any other field. The answer is
at most 256 KiB.

**Read one photo**, for every model call of a chat that has it:

```json
{ "method": "imageRead", "body": { "chatId": "…", "id": "…" } }
```

`200` with the raw bytes, at most `maxBytes`. Karaka takes the type from
the bytes, not from `Content-Type`.

| Status | What Karaka does |
| --- | --- |
| `404`, `410` | The photo is gone, or isn't this chat's. A prompt naming it is refused; in a history, the model reads `[image no longer available; …]`. |
| `408`, `425`, `429`, `5xx`, no answer in time | Temporary. The prompt fails with a 503; a model call is retried. |
| Anything else but `200`, a redirect included | The prompt fails; in a history, the model reads `[image could not be loaded this time; …]`, and Karaka logs why. |

**The application must check, on every call**, lookup and read alike:

1. the token, as for a tool call: purpose `tools`, and a grant, without
   which it refuses the call;
2. that `chatId` is the grant's `chatId`;
3. that each photo belongs to the grant's user;
4. that the photo is in that chat, or was uploaded by that user and is in
   no chat yet.

**It must also check each photo when it is uploaded**: decode it, and keep
only a whole PNG, JPEG, WebP or GIF whose real size it records. *Why:
Karaka doesn't decode photos. A model provider refuses a request with a
damaged one, and every later request of the chat repeats it.*

It answers `404` when 3 or 4 fails, the same as for an id that never
existed. *Why: Karaka passes on ids a browser wrote. Only the application
knows whose they are.*

## Keys

- **Karaka's signing key**: an ES256 private key, PKCS #8 PEM, read
  through a credential reference (the credential store, the environment or
  the `.env` layers), never inline in a config file; with its `kid`.
- **An application's public keys**, in Karaka's config per application: a
  list of `{ kid, publicKey }`, SPKI PEM. Public keys may be inline or a
  credential reference.
- **The application's side** mirrors this in the SDK: its private key by
  reference, Karaka's public keys by `kid`.
- **One key pair per deployment**: no two deployments share a key, and a
  verifier lists only the keys of the one deployment it trusts per
  application. *Why: the key is what tells deployments apart.*
- **Rotation**: a verifier lists two keys, old and new; the signer
  switches `kid`; the old key is removed once 60 s (900 s for grants) have
  passed. *Why: a key id per key makes rotation a config change with no
  window of refusals.*

## Replay

Each verifier instance remembers the `jti`s it accepted until their `exp`
plus the skew, and refuses one it has seen. The cache is per instance; a
shared store isn't part of the contract. *Why: a 60 s token is still
replayable inside its window by anyone who saw it; the cache costs one set
per instance, and a shared store can be added later without changing the
token.* Because of the cache, a signer never resends a token: each
attempt, a retry too, gets a fresh one. A grant's `jti` isn't tracked: a grant is meant to be
reused for every call of its request.

## Refusals

A verifier refuses with HTTP 401 and one body for every case,
`{"error":"invalid_service_token"}`, so a caller learns nothing about which
check failed; the code below is logged.

| Code | When |
| --- | --- |
| `SERVICE_TOKEN_MISSING` | No `Authorization: Bearer` value. |
| `SERVICE_TOKEN_TOO_LARGE` | Over 12,000 bytes. |
| `SERVICE_TOKEN_MALFORMED` | Not three base64url parts, or a part isn't JSON. |
| `SERVICE_TOKEN_HEADER` | `alg` isn't `ES256`, `typ` isn't `karaka-service+jwt`, a key-location header is present, or `kid` is missing. |
| `SERVICE_TOKEN_KEY` | `kid` names no configured key of the expected signer. |
| `SERVICE_TOKEN_SIGNATURE` | The signature doesn't verify. |
| `SERVICE_TOKEN_ISSUER` | `iss` or `sub` isn't the expected signer. |
| `SERVICE_TOKEN_AUDIENCE` | `aud` isn't this recipient and purpose, or `purpose` disagrees. |
| `SERVICE_TOKEN_TIME` | `iat`, `exp` or `jti` missing; `exp ≤ iat`; `exp − iat > 60`; outside the skew. |
| `SERVICE_TOKEN_REPLAYED` | `jti` seen before. |
| `SERVICE_TOKEN_GRANT` | A grant on a purpose that takes none; the grant fails its own checks; or it doesn't match the call. |

A verifier that isn't configured (no keys) refuses every token with
`SERVICE_TOKEN_KEY`; it never accepts.

## Play This Life's flows on this contract

| Today | On this contract |
| --- | --- |
| Karaka → app tool endpoint: `karaka`/`tools` token, `delegation` = tool grant (`delegated-access`'s `authorizeCallback`, the app's `tool-access.ts`) | `tools`, `grant` = the admission's grant; workers' calls (`assessment:` and `memory:` users) and the connection's own requests (`initialize`, `tools/list`) without one. A fresh token for every request. An application with public keys gets these in place of server-auth's fixed `toolCredential`; one without keys keeps it. |
| Karaka → app approvals: `approvals` with a delegation | `approvals`, `grant` as above. (No approvals route in the app's current tree; only older copies.) |
| Karaka → app admission: `admission` token in `X-Karaka-Service-Authorization`, the user's browser credential in `Authorization` (`app/api/agent/admission/route.ts`) | `admission` token in `Authorization`; the browser credential moves to `X-Karaka-User-Credential`, as `Bearer <credential>`. The body stays `{ method, body }`; the answer stays Play This Life's: `{ owner }`, and for `applicationPrompt` also `grant` (Play This Life's `toolCredential`, renamed) and `expiresAt` (milliseconds), which Karaka keeps to expire the grant without opening it. *Why: every service call has its token in the same place.* |
| Karaka → app usage: `usage` token (`usage-outbox.mjs`, `app/api/agent/usage/route.ts`) | `usage`, unchanged in shape. |
| App → Karaka: `app`/`service-api` token for `/v1/assessment-work` (`assessment-events`, the app's assessment worker) | `assessment-work`. |
| App → Karaka: `app`/`service-api` token for `/v1/delegated-access` (`delegated-access`) | `delegated-access`. |
| App → Karaka: `app`/`service-api` token for `/v1/health` (`delegated-access`, the app's `checkKarakaStorage`) | `health`. |
| App → Karaka: `app`/`service-api` token for the chat API under `/v1` (`DelegatedServerAuth.authenticate`, used by application-http) | `chats`, for an application with public keys. An application without keys keeps server-auth's fixed `chatCredential` (Karaka's generic mode); one application can't have both. |
| Browser credentials and the events credential (`tokens.ts`, `karaka-browser-auth`) | Not service tokens; unchanged here. |

## Implementation and tests

- **Rust**: `karaka-server-auth`'s `ServiceCredentials` seam gains the
  real signer and verifier, replacing `FixedServiceCredential`. The seam
  grows to carry a grant on signing and to return the verified claims
  (and grant) on verifying. ES256 through `ring`, already a dependency;
  the base64url and SPKI code `karaka-browser-auth` had now lives in
  `karaka-jws`, which both crates use, with PKCS #8 signing added. The
  tokens are `karaka-server-auth::token`. Configured from the
  `server-auth` row, read when the runtime starts:

  ```yaml
  - name: server-auth
    config:
      karakaId: local                       # this deployment
      signingKeyId: karaka-1
      signingKeyCredential: KARAKA_SIGNING_KEY   # PKCS #8 PEM, by reference only
      applications:
        - id: play-this-life
          toolCredential: PTL_TOOLS
          publicKeys:
            - { kid: app-1, publicKeyCredential: PTL_SERVICE_PUBLIC_KEY }
            - kid: app-2
              publicKey: |
                -----BEGIN PUBLIC KEY-----
                ...
  ```

  A PEM read from a credential may have `\n` for its newlines, as Play
  This Life reads them. Each usage delivery attempt signs a fresh `usage`
  token; `/v1/assessment-work` verifies `assessment-work` tokens from its
  application's keys.
- **TypeScript**: Karaka's SDK (`@karaka-ai/sdk`, `src/service-tokens.ts`)
  exports `signServiceToken`, `createServiceTokenVerifier` (whose
  `verify` holds the per-instance replay cache), `issueGrant` and
  `verifyGrant` for applications, with the same checks in the same order
  as the Rust side, down to JSON number and base64url handling.
- **Shared vectors**: `crates/karaka-server-auth/tests/vectors/
  service-tokens.json`, with test-only P-256 key pairs (Karaka's, the
  application's, and one neither configures; marked as such, not
  secrets), fixed `now` values, and tokens: one valid per purpose, one
  with a grant, one per refusal code, the skew's edges, and grants. ES256 signatures are randomized, so vectors are verified, not
  re-signed.
- **Both directions**: the TS SDK verifies the shared vectors, which Rust
  signed; Rust verifies `crates/karaka-server-auth/tests/vectors/
  ts-signed.json`, which the SDK's `scripts/sign-ts-vectors.mjs` signed
  with the vectors' test-only keys, including hand-written parsing edges
  with the code both sides give. Each side also round-trips its own
  tokens.

## Decided

1. **Replay: a per-instance `jti` cache only.** It is complete for one
   Karaka process and partial for an app on several instances; a shared
   store can be added later without changing the token.
2. **No deployment claim.** Each deployment has its own `karakaId` or
   `applicationId` and its own key pair, and the contract requires it
   (Parties, Keys). The signature binds the key, so separate keys already
   isolate deployments; a claim would add nothing, and costs nothing
   either way.
3. **One purpose per Karaka route** for app → Karaka calls,
   `assessment-work` and `delegated-access`, in place of one
   `service-api`. A leaked token then opens only its own route.
4. **The grant's lifetime cap is 900 s**, long enough for a human
   approval inside one request, as Play This Life has it.
5. **`health` and `chats` are purposes too**, by decision 3's rule:
   `/v1/health` takes `health`, application-http's `/v1` chat API takes
   `chats`. server-auth's `chatCredential` stays only for applications
   without public keys, Karaka's generic fixed-secret mode, and an
   application with keys may not have one (refused at start). *Why: one
   way in per application, and a leaked token opens one route.*
6. **The admission answer's grant is `grant`**, the spec's term, not
   Play This Life's `toolCredential`, which collided with server-auth's
   `toolCredential`; `owner` and `expiresAt` (milliseconds) stay. The
   user credential travels as `X-Karaka-User-Credential: Bearer
   <credential>`.
7. **An application with public keys has no `toolCredential`**: its
   tool endpoint gets `tools` tokens, by decision 5's per-route rule.
