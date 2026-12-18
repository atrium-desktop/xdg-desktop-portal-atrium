# atrium-portal-request

The `org.freedesktop.impl.portal.Request` lifecycle for the atrium portal.

Every portal backend method receives a `handle` object path from the frontend.
The method registers an object at exactly that path for the duration of the
call, removes it before replying, and answers cancellation (`Request.Close`)
with response code 1. This crate owns that request lifecycle together with the
shared admission, driver, and worker-supervision primitives every interface
builds on.

## Contents

| Item | Role |
|---|---|
| `RequestTracker` | Which request paths are active and which the user closed |
| `register` / `finish` | Export and withdraw the request object |
| `dispatch` | Register, hand one job to a worker, await its reply, finish |
| `caller` (`CallerGuard`) | Frontend-only D-Bus sender admission (`org.freedesktop.portal.Desktop`) |
| `driver` (`Driver`, `block_on`) | Dedicated zbus 6 connection driver thread (ADR-0029) |
| `worker` (`Supervisor`, `ActivePool`) | Bounded supervised job queues and concurrent task pools (ADR-0028) |
| `sync` | Poison-tolerant locking for the bookkeeping above |
| `die_with_parent` | Linux `PR_SET_PDEATHSIG` helper for test subprocess hygiene |

## The lock policy is part of the contract

`sync` is not a general utility grab bag. Its module documentation records a
process-wide decision: the daemon is D-Bus-activated and resident, so a
panicking worker must not poison a lock into a permanent crash loop. The
helpers recover the inner state and log once per recovery. They must not be
used where a partially applied multi-field mutation would corrupt; keep the
crash (or restructure the state) there instead.

## Scope

The crate is a `publish = false` workspace member and is not a stable
interface. It was named `atrium-portal-runtime` until [ADR-0025] fixed the
workspace topology: `runtime` is a generic container name that invites
unrelated code, and this crate has exactly one responsibility. ScreenCast's
session registry and restore-token store live with that interface instead,
because nothing outside ScreenCast uses them.

[ADR-0025]: ../../docs/adr/0025-workspace-crate-topology.md
