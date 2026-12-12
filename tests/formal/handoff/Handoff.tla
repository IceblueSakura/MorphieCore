------------------------------ MODULE Handoff ------------------------------
\* Sync commit: ec7e463690a148d5ebc8f68a51ae92b1c7c4d29f
\* crates/morphiecore-gateway/src/body.rs
\* One final success chunk, one Output::poll_next and one worker cancellation
\* (deadline or shutdown in respond_producer). The oneshot receiver is live
\* during the race: expiry may continue polling the producer after cancel.
\* Excludes receiver failure, consumer drop, transport, retries and settlement.

VARIABLES frame, reader, cancel
vars == <<frame, reader, cancel>>

\* send_chunk froze publication before queueing. Output has the chunk, but
\* the reader has not taken the handoff mutex or acknowledged any final bytes.
Init == /\ frame = "Queued"
        /\ reader = "Ready"
        /\ cancel = "Pending"

\* Output::poll_next checks for revocation under the handoff mutex.
Check == /\ reader = "Ready"
         /\ reader' = IF frame = "Revoked" THEN "Rejected" ELSE "HoldingLock"
         /\ UNCHANGED <<frame, cancel>>

\* ack.send and recording FinalHandoff::Accepted are indivisible with respect
\* to Status::cancel, not with respect to the producer observing the oneshot.
Ack == /\ reader = "HoldingLock"
       /\ reader' = "HandedOff"
       /\ frame' = "Accepted"
       /\ UNCHANGED cancel

\* Status::cancel takes that same mutex. Its return value is the worker's
\* independent observation of who won, not a copy of the final frame state.
Cancel == /\ cancel = "Pending"
          /\ reader # "HoldingLock"
          /\ cancel' = IF frame = "Accepted" THEN "Lost" ELSE "Won"
          /\ frame' = IF frame = "Accepted" THEN frame ELSE "Revoked"
          /\ UNCHANGED reader

Done == /\ reader \in {"HandedOff", "Rejected"}
        /\ cancel # "Pending"
        /\ UNCHANGED vars

Next == Check \/ Ack \/ Cancel \/ Done

NoDoubleWin == ~(cancel = "Won" /\ reader = "HandedOff")
AcceptedIsFinal == reader = "HandedOff" => frame = "Accepted"
RejectedOnlyIfRevoked == reader = "Rejected" => frame = "Revoked" /\ cancel = "Won"
=============================================================================
