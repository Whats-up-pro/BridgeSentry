// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

/// Minimal ERC-20 a user has approved to the aggregator. Self-contained so the
/// fixture compiles with no cross-directory import.
contract BridgedToken {
    string public name = "Bridged USD";
    uint8 public constant decimals = 18;
    uint256 public totalSupply;
    mapping(address => bool) public minter;
    mapping(address => uint256) public balanceOf;
    mapping(address => mapping(address => uint256)) public allowance;

    event Transfer(address indexed from, address indexed to, uint256 value);
    event Approval(address indexed owner, address indexed spender, uint256 value);

    constructor() {
        minter[msg.sender] = true;
    }

    function mint(address to, uint256 amount) external {
        require(minter[msg.sender], "not minter");
        totalSupply += amount;
        balanceOf[to] += amount;
        emit Transfer(address(0), to, amount);
    }

    function approve(address spender, uint256 amount) external returns (bool) {
        allowance[msg.sender][spender] = amount;
        emit Approval(msg.sender, spender, amount);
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

/// Patched LI.FI/Jumper aggregator facet. The external call target must be an
/// allowlisted DEX and the ERC-20 transferFrom selector is rejected, which is
/// LI.FI's actual remediation (a DEX/selector allowlist). A token a victim
/// approved is not an allowlisted DEX, so the arbitrary-call drain reverts. The
/// function signature is identical to the vulnerable variant.
contract LiFiDiamond {
    address public owner;
    mapping(address => bool) public dexAllowlist;

    event GasZipDeposit(address indexed receiver, address indexed callTo);

    constructor() {
        owner = msg.sender;
    }

    function setDex(address dex, bool allowed) external {
        require(msg.sender == owner, "only owner");
        dexAllowlist[dex] = allowed;
    }

    function depositToGasZipERC20(address callTo, bytes calldata callData, address receiver) external {
        require(dexAllowlist[callTo], "callTo not allowlisted");
        require(bytes4(callData) != bytes4(0x23b872dd), "transferFrom blocked");
        (bool ok, ) = callTo.call(callData);
        require(ok, "swap failed");
        emit GasZipDeposit(receiver, callTo);
    }
}
