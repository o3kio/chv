-- cluster-1.0 E01: bounded previous-serial rotation proof (ADR-029 §3).
--
-- A rotation whose response was lost after the control plane committed leaves
-- the agent serving the previously issued certificate while the store records
-- the newly minted serial. The next rotation may prove possession with the
-- immediately previous serial, but the compare-and-swap still runs against the
-- current serial. These columns keep exactly one prior client/server serial:
-- there is no unbounded history and no containment table in this wave.
--
-- A successful rotation records the pre-rotation values here. When the proof
-- used the previous serial, that same serial stays recorded so a repeated
-- failed delivery cannot wedge the node. Re-enrollment (upsert) clears both:
-- an identity from an older enrollment is never a valid predecessor.
ALTER TABLE nodes ADD COLUMN previous_certificate_serial TEXT;
ALTER TABLE nodes ADD COLUMN previous_server_certificate_serial TEXT;
