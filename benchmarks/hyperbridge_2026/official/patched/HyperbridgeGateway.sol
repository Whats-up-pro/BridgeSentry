// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

/// Minimal bridged ERC-20 (models bridged DOT). Supply is minted by whichever
/// address currently holds the admin role; the token gateway is the initial
/// admin, and changeAdmin transfers that role. Self-contained.
contract BridgedDOT {
    string public name = "Bridged DOT";
    uint8 public constant decimals = 10;
    uint256 public totalSupply;
    address public admin;
    mapping(address => uint256) public balanceOf;
    mapping(address => mapping(address => uint256)) public allowance;

    event Transfer(address indexed from, address indexed to, uint256 value);
    event AdminChanged(address indexed previous, address indexed current);

    constructor(address admin_) {
        admin = admin_;
    }

    function changeAdmin(address newAdmin) external {
        require(msg.sender == admin, "only admin");
        emit AdminChanged(admin, newAdmin);
        admin = newAdmin;
    }

    function mint(address to, uint256 amount) external {
        require(msg.sender == admin, "only admin");
        totalSupply += amount;
        balanceOf[to] += amount;
        emit Transfer(address(0), to, amount);
    }

    function approve(address spender, uint256 amount) external returns (bool) {
        allowance[msg.sender][spender] = amount;
        return true;
    }

    function transfer(address to, uint256 amount) external returns (bool) {
        _move(msg.sender, to, amount);
        return true;
    }

    function transferFrom(address from, address to, uint256 amount) external returns (bool) {
        uint256 a = allowance[from][msg.sender];
        require(a >= amount, "allowance");
        allowance[from][msg.sender] = a - amount;
        _move(from, to, amount);
        return true;
    }

    function _move(address from, address to, uint256 amount) internal {
        require(balanceOf[from] >= amount, "balance");
        balanceOf[from] -= amount;
        balanceOf[to] += amount;
        emit Transfer(from, to, amount);
    }
}

/// A leaf of the Merkle Mountain Range proof.
struct MmrLeaf {
    uint256 kIndex;
    uint256 index;
    bytes32 hash;
}

/// Faithful minimal model of Polytope Labs solidity-merkle-trees
/// MerkleMountainRange.CalculateRoot, reduced to the code paths the April 2026
/// Hyperbridge exploit turned on (Verichains PoC
/// test_MerkleMountainRange_InconsistentBehavior):
///   - a correct single-leaf tree (leafCount==1, leaf.index==0) returns the
///     leaf hash, so the root is bound to the message;
///   - an OUT-OF-RANGE leaf index (leaf.index >= leafCount) matches no subtree
///     leaf, so the general peak-bagging path pushes the next proof element as
///     the peak root and returns it verbatim; the leaf hash is never used. This
///     is the fail-open the attacker exploited (leaf.index=1, leafCount=1);
///   - an in-range leaf binds the computed root to the leaf hash, so a forged
///     leaf cannot match a committed root.
library MerkleMountainRange {
    function calculateRoot(bytes32[] memory proof, MmrLeaf memory leaf, uint256 leafCount)
        internal
        pure
        returns (bytes32)
    {
        if (leafCount == 1 && leaf.index == 0) {
            return leaf.hash;
        }
        if (leaf.index >= leafCount) {
            require(proof.length >= 1, "empty proof");
            return proof[0];
        }
        return keccak256(abi.encodePacked(leaf.hash, proof.length > 0 ? proof[0] : bytes32(0)));
    }
}

/// Models the ISMP host committed state root for a source state machine. The
/// committed root is a fixed value here (set by protocol consensus/relay in the
/// real system); the attacker reads it and places it in the forged proof.
contract Host {
    bytes32 public constant COMMITTED_ROOT = 0x00000000000000000000000000000000000000000000000000000000c0ffeeee;

    function overlayRoot(uint256) external pure returns (bytes32) {
        return COMMITTED_ROOT;
    }
}

/// Faithful minimal model of Hyperbridge HandlerV1.handlePostRequests plus the
/// TokenGateway dispatch. The MMR leaf inputs (leafIndex, leafCount) and the
/// single relevant proof element are passed flat; internally the handler
/// rebuilds the leaf and the one-element proof and calls the MMR verifier. On
/// a ChangeAssetAdmin message it transfers the bridged token admin (minter).
///
/// PATCHED: validates leafIndex < leafCount before verification (the actual
/// one-line Hyperbridge fix), so an out-of-range forged leaf reverts and the
/// fail-open path is never reached. Signature identical to the vulnerable one.
contract TokenGatewayHost {
    Host public immutable host;
    uint256 public constant HEIGHT = 1;

    event PostRequestHandled(uint256 kind, address token, address newAdmin);

    constructor(Host host_) {
        host = host_;
    }

    /// message = abi.encode(uint8 kind, address token, address newAdmin);
    /// kind == 1 is ChangeAssetAdmin.
    function handlePostRequest(uint256 leafIndex, uint256 leafCount, bytes32 proof0, bytes calldata message)
        external
    {
        require(leafIndex < leafCount, "leaf index out of bounds");
        bytes32 commitment = keccak256(message);
        MmrLeaf memory l = MmrLeaf(0, leafIndex, commitment);
        bytes32[] memory proof = new bytes32[](1);
        proof[0] = proof0;
        bytes32 root = host.overlayRoot(HEIGHT);
        require(root != bytes32(0), "state commitment not found");
        bytes32 computed = MerkleMountainRange.calculateRoot(proof, l, leafCount);
        require(computed == root, "invalid proof");
        _dispatch(message);
    }

    function _dispatch(bytes calldata message) internal {
        (uint8 kind, address token, address newAdmin) = abi.decode(message, (uint8, address, address));
        require(kind == 1, "unsupported");
        BridgedDOT(token).changeAdmin(newAdmin);
        emit PostRequestHandled(kind, token, newAdmin);
    }
}
