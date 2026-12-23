package com.lilia.remote

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.io.File
import java.net.InetAddress

class PcDiscoveryTest {
    private val fingerprint = "ab".repeat(32)
    private val announced = DiscoveredPc("书房", "https://192.168.1.9:41478", fingerprint)

    @Test
    fun announcementsBecomeEncryptedAddresses() {
        val ipv4 = InetAddress.getByAddress(byteArrayOf(192.toByte(), 168.toByte(), 1, 9))

        assertEquals(announced, discoveredPc("书房", ipv4, 41478, fingerprint.toByteArray()))
        assertNull("a PC without a fingerprint cannot be verified", discoveredPc("书房", ipv4, 41478, null))
        assertNull(discoveredPc("书房", null, 41478, fingerprint.toByteArray()))
    }

    @Test
    fun offersOnlyTheStepThatWorksForEachPc() {
        val link = link(bridge = "https%3A%2F%2F10.0.0.2%3A41478", fp = fingerprint)
        val action = nearbyPcAction(announced, emptyList(), link) as NearbyPcAction.UseAddress
        val filled = PairingUriParser.parse(action.pairingUri).getOrThrow()

        assertEquals(announced.bridgeUrl, filled.bridgeUrl)
        assertEquals("ticket-1", filled.ticketId)
        assertEquals("客厅 PC", filled.pcName)
        assertEquals(NearbyPcAction.Ready, nearbyPcAction(announced, emptyList(), action.pairingUri))

        val saved = savedPc(fingerprint)
        assertEquals(NearbyPcAction.Connect(saved), nearbyPcAction(announced, listOf(saved), ""))
    }

    @Test
    fun neverSendsAPairingLinkOrASavedPcToAnotherIdentity() {
        val otherLink = link(bridge = "https%3A%2F%2F10.0.0.2%3A41478", fp = "cd".repeat(32))
        val unencryptedLink = link(bridge = "http%3A%2F%2F10.0.0.2%3A41478", fp = null)
        val others = listOf(savedPc("cd".repeat(32)), savedPc(""))

        assertEquals(NearbyPcAction.NeedsCode, nearbyPcAction(announced, others, otherLink))
        assertEquals(NearbyPcAction.NeedsCode, nearbyPcAction(announced, others, unencryptedLink))
        others.forEach { assertNull(movedPc(it, listOf(announced))) }
    }

    @Test
    fun aPcHasMovedOnlyWhenItsSavedAddressIsNoLongerAnnounced() {
        val saved = savedPc(fingerprint)
        val stillThere = announced.copy(bridgeUrl = saved.bridgeUrl)

        assertEquals(announced, movedPc(saved, listOf(announced)))
        assertNull(movedPc(saved, listOf(announced, stillThere)))
    }

    @Test
    fun matchesTheSharedDiscoveryContract() {
        val contract = JSONObject(
            File("../../../crates/lilia-contracts/contracts/remote-control-command-contract.json").readText(),
        ).getJSONObject("discovery")

        assertEquals(contract.getString("serviceType"), DISCOVERY_SERVICE_TYPE)
        assertEquals(contract.getString("certificateFingerprintKey"), DISCOVERY_FINGERPRINT_KEY)
    }

    private fun link(bridge: String, fp: String?): String =
        "lilia-remote://pair?v=1&ticket=ticket-1&challenge=c&endpoint=pc-1" +
            "&name=%E5%AE%A2%E5%8E%85+PC&bridge=$bridge" + fp?.let { "&fp=$it" }.orEmpty()

    private fun savedPc(fingerprint: String): SavedPc = SavedPc(
        endpointId = "pc-1",
        displayName = "书房",
        protocolVersion = 1,
        pairingUri = "",
        bridgeUrl = "https://10.0.0.2:41478",
        lastActiveAt = 1,
        certificateFingerprint = fingerprint,
    )
}
