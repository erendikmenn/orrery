-- One call at a time uses a lease's own reservation (decision K9, chaos
-- C-OR-02).
--
-- A lease's reservation stays the lease's (`lease_reserved`) until the call
-- that uses it settles, so a proxy that dies between the provider's answer and
-- the settlement has the reservation returned when the lease ends.
-- `lease_call_open` marks that a call of the current lease already uses it:
-- a second call made before the first settles reserves anew instead of
-- reusing the same reservation. Only meaningful while `lease_reserved` is
-- true; every new lease clears it.
--
-- Additive only, so the previous release's processes keep working on this
-- schema during a roll (ADR 0038): they never set it, and a stale true left by
-- a lease they took only makes a call reserve anew.

ALTER TABLE jobs ADD COLUMN lease_call_open boolean NOT NULL DEFAULT false;
