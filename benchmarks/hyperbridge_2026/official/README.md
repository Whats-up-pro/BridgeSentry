# hyperbridge_2026 (held-out incident)

Faithful minimal re-implementation of the Hyperbridge / ISMP TokenGateway exploit
of 13 April 2026, used only as a held-out test of grounded seed generation
(`docs/heldout_zetachain_protocol.md` governs the held-out method).

Root cause: a missing `leaf.index < leafCount` bounds check in the MMR proof
verifier (`MerkleMountainRange.CalculateRoot`). An out-of-range leaf index
bypassed the single-leaf early-exit and fell into the general path, which
returns `proof[0]` verbatim; the attacker set `proof[0]` to the committed
overlay root, so a fully forged cross-chain message verified. The forged
`ChangeAssetAdmin` message granted the attacker the bridged-token minter-admin
role, and the attacker minted unbacked supply. The patched variant adds the
one-line `require(leafIndex < leafCount)`.

Reduced minimal model: the MMR verifier keeps the two documented code paths
(single-leaf-correct vs out-of-range-fail-open); the handler exposes
leafIndex/leafCount/proof0/message flat and rebuilds the leaf and one-element
proof internally. Destination-direct (the attacker calls the Ethereum handler
with a forged proof; no legitimate relay step). Not in the grounded-generation
design set; dated after the models' training cutoff. Mechanism (forged-proof
mint) is distinct from the approved-token drain of ZetaChain and LiFi.
