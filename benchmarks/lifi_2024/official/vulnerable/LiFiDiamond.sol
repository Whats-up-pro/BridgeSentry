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

/// Faithful minimal model of the LI.FI/Jumper aggregator facet exploited on
/// 16 July 2024 (about US$9.7M). The real GasZipFacet.depositToGasZipERC20
/// forwarded a user-controlled swap descriptor to LibSwap.swap, which performed
/// an external call to a caller-chosen target with caller-chosen calldata
/// WITHOUT validating the target or the function selector against the
/// aggregator's DEX/selector allowlist. Because users hold standing (often
/// infinite) ERC-20 approvals to the aggregator, an attacker set the target to
/// the token and the calldata to transferFrom(victim, attacker, amount), using
/// the aggregator as the spender to drain approved balances.
///
/// The security-relevant fields of the swap descriptor are the call target and
/// the calldata; the descriptor is reduced to those two here. Sources:
/// Decurity, Verichains, BlockSec; verified GasZipFacet source on Arbiscan.
contract LiFiDiamond {
    event GasZipDeposit(address indexed receiver, address indexed callTo);

    /// VULNERABLE: no allowlist on `callTo`/selector, so the delivered call runs
    /// verbatim and a victim's approval to this contract is drained.
    function depositToGasZipERC20(address callTo, bytes calldata callData, address receiver) external {
        (bool ok, ) = callTo.call(callData);
        require(ok, "swap failed");
        emit GasZipDeposit(receiver, callTo);
    }
}
