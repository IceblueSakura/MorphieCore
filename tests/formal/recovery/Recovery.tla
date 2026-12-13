----------------------------- MODULE Recovery -----------------------------
EXTENDS Naturals, Sequences
\* Sync commit: f81252d1dc9e9a831650413fa874e655253c3a16
\* crates/morphiecore-gateway/src/generation/{exchange,intake}.rs
\* produce_chain fixes the target before the first
\* dispatch. Abstract one eligible failure, cleanup, veto/wait and retry.
\* Time is before/at the recovery deadline. Ready is projected content or
\* a validated eligible terminal, not headers, publication, EOF or ACK.
\* Excludes classification, transport, health and final handoff arbitration.
VARIABLES target, sends, phase, published, due, ready
vars == <<target, sends, phase, published, due, ready>>

Init == /\ target \in {"A", "B"}
        /\ sends = <<>> /\ phase = "Idle"
        /\ published = FALSE /\ due = FALSE /\ ready = FALSE

Send == /\ phase = "Idle" /\ Len(sends) < 2 /\ ~due
        /\ ~published
        /\ sends' = Append(sends, <<target, published, phase>>)
        /\ phase' = "Active"
        /\ UNCHANGED <<target, published, due, ready>>

Publish == /\ phase = "Active" /\ ~published /\ (~due \/ ready)
           /\ published' = TRUE
           /\ UNCHANGED <<target, sends, phase, due, ready>>

\* Failure starts the clock. Dropping the old response precedes re-dispatch.
Fail == /\ phase = "Active" /\ phase' = "Cleanup"
        /\ UNCHANGED <<target, sends, published, due, ready>>
Release == /\ phase = "Cleanup" /\ phase' = "Idle"
           /\ UNCHANGED <<target, sends, published, due, ready>>

Tick == /\ phase # "Done" /\ ~due /\ (Len(sends) = 2 \/ (Len(sends) = 1 /\ phase # "Active"))
        /\ due' = TRUE /\ UNCHANGED <<target, sends, phase, published, ready>>

Ready == /\ phase = "Active" /\ Len(sends) = 2 /\ ~ready
         /\ ~due
         /\ ready' = TRUE /\ UNCHANGED <<target, sends, phase, published, due>>

\* Cancellation, veto, expiry, or ordinary return. No further sends.
Stop == /\ phase' = "Done" /\ UNCHANGED <<target, sends, published, due, ready>>
Next == Stop \/ Send \/ Publish \/ Fail \/ Release \/ Tick \/ Ready

SerialSameTarget == Len(sends) <= 2 /\ \A i \in DOMAIN sends : sends[i] = <<target, FALSE, "Idle">>
NoLateReadiness == [][(due /\ ~ready) => ~ready']_vars
=============================================================================
