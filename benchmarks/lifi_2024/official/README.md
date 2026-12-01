# lifi_2024 (held-out incident)

Faithful minimal re-implementation of the LI.FI/Jumper aggregator facet exploit
of 16 July 2024 (~US$9.7M), used only as a held-out test of grounded seed
generation (`docs/heldout_zetachain_protocol.md` governs the held-out method).

Root cause: `GasZipFacet.depositToGasZipERC20` forwarded a user-controlled swap
descriptor to `LibSwap.swap`, which made an external call to a caller-chosen
target with caller-chosen calldata with no allowlist. With standing ERC-20
approvals to the aggregator, the attacker set the target to the token and the
calldata to `transferFrom(victim, attacker, amount)`, draining approved
balances. The patched variant restores the DEX/selector allowlist.

Single-chain drain modeled on the destination side; the swap descriptor is
reduced to its security-relevant fields (call target, calldata). Not in the
grounded-generation design set; dated after the models' training cutoff.
