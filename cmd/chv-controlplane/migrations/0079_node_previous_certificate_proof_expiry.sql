-- cluster-1.0 E01: bound predecessor rotation proof with an expiry (ADR-029 §3).
--
-- 0077 kept one predecessor so a rotation whose response was lost could be
-- retried. That predecessor stayed usable indefinitely, and a predecessor
-- proof re-recorded the same serial as the predecessor, so a superseded
-- certificate was reusable authority: it could mint fresh material, displace
-- the live current credential, and lock that credential out of rotation.
--
-- A successful rotation now records the displaced current credential as the
-- predecessor (consuming whichever serial proved possession) and stamps it
-- with the end of a short recovery window. A predecessor proof is accepted
-- only while that timestamp is still in the future; afterwards the superseded
-- serial can no longer rotate. The window length lives in code
-- (`chv_controlplane_store::PREVIOUS_CERTIFICATE_PROOF_WINDOW_SECS`).
ALTER TABLE nodes ADD COLUMN previous_certificate_proof_expires_at TEXT;

-- Existing predecessors have no recorded rotation time. Leave them NULL, which
-- the rotation guard treats as already expired: an upgraded install must not
-- keep granting unbounded recovery authority. Nodes that lose a rotation at
-- upgrade time recover through re-enrollment.
