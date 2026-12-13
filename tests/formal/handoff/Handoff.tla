------------------------------ MODULE Handoff ------------------------------
\* Sync commit: 349960e1706a23b9982932b8735f12019509b689
\* crates/morphiecore-gateway/src/body.rs
\* One final success chunk, one Output::poll_next and one worker cancellation
\* (deadline or shutdown in respond_producer). The oneshot receiver is live
\* during the race: expiry may continue polling the producer after cancel.
\* Excludes receiver failure, consumer drop, transport, retries and settlement.

VARIABLES frame, reader, cancel
vars == <<frame, reader, cancel>>

\* A prefix already froze publication. The producer may still run after
\* cancellation to frame an error (error delivery itself is not modeled).
Init == /\ frame = "Open"
        /\ reader = "Waiting"
        /\ cancel = "Pending"

\* send_chunk checks and reserves the final slot under the handoff mutex.
Queue == /\ reader = "Waiting"
         /\ frame = "Open"
         /\ frame' = "Queued"
         /\ reader' = "Ready"
         /\ UNCHANGED cancel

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
          /\ frame' = CASE frame = "Accepted" -> frame
                        [] frame = "Open" -> "ErrorOnly"
                        [] OTHER -> "Revoked"
          /\ UNCHANGED reader

Done == /\ (reader \in {"HandedOff", "Rejected"} \/ frame = "ErrorOnly")
        /\ cancel # "Pending"
        /\ UNCHANGED vars

Next == Queue \/ Check \/ Ack \/ Cancel \/ Done

NoDoubleWin == ~(cancel = "Won" /\ reader = "HandedOff")
AcceptedIsFinal == reader = "HandedOff" => frame = "Accepted"
RejectedOnlyIfRevoked == reader = "Rejected" => frame = "Revoked" /\ cancel = "Won"
=============================================================================
