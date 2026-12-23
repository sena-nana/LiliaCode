package com.lilia.remote

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.callbackFlow
import java.net.Inet4Address
import java.net.InetAddress
import java.net.URLEncoder

internal const val DISCOVERY_SERVICE_TYPE = "_lilia-remote._tcp"
internal const val DISCOVERY_FINGERPRINT_KEY = "fp"

/**
 * A PC announcing itself on the local network.
 *
 * Announcements are not authenticated. [certificateFingerprint] may only be compared with one
 * learned from a pairing link, never trusted by itself.
 */
data class DiscoveredPc(
    val name: String,
    val bridgeUrl: String,
    val certificateFingerprint: String,
)

/** What the pairing screen can do with a discovered PC. */
sealed interface NearbyPcAction {
    /** Already paired: connect at the announced address. */
    data class Connect(val pc: SavedPc) : NearbyPcAction

    /** The entered pairing link belongs to this PC but names another address. */
    data class UseAddress(val pairingUri: String) : NearbyPcAction

    /** The entered pairing link already points here. */
    data object Ready : NearbyPcAction

    /** Unknown PC: its pairing code is needed first. */
    data object NeedsCode : NearbyPcAction
}

fun nearbyPcAction(
    discovered: DiscoveredPc,
    savedPcs: List<SavedPc>,
    pairingUri: String,
): NearbyPcAction {
    val ticket = PairingUriParser.parse(pairingUri).getOrNull()
    if (ticket != null && ticket.certificateFingerprint == discovered.certificateFingerprint) {
        if (ticket.bridgeUrl.trimEnd('/') == discovered.bridgeUrl) return NearbyPcAction.Ready
        return NearbyPcAction.UseAddress(withBridgeUrl(ticket.rawUri, discovered.bridgeUrl))
    }
    val saved = savedPcs.firstOrNull { it.certificateFingerprint == discovered.certificateFingerprint }
    return if (saved != null) NearbyPcAction.Connect(saved) else NearbyPcAction.NeedsCode
}

/** Returns the announcement of [pc] if it moved to another address. */
fun movedPc(pc: SavedPc, discovered: List<DiscoveredPc>): DiscoveredPc? {
    if (pc.certificateFingerprint.isBlank()) return null
    val announced = discovered.filter { it.certificateFingerprint == pc.certificateFingerprint }
    if (announced.any { it.bridgeUrl == pc.bridgeUrl.trim().trimEnd('/') }) return null
    return announced.firstOrNull()
}

private fun withBridgeUrl(pairingUri: String, bridgeUrl: String): String {
    val (base, query) = pairingUri.split('?', limit = 2)
    val parameters = query.split('&').joinToString("&") { parameter ->
        if (parameter.substringBefore('=') == "bridge") {
            "bridge=${URLEncoder.encode(bridgeUrl, "UTF-8")}"
        } else {
            parameter
        }
    }
    return "$base?$parameters"
}

internal fun discoveredPc(
    name: String?,
    address: InetAddress?,
    port: Int,
    fingerprint: ByteArray?,
): DiscoveredPc? {
    val certificateFingerprint = fingerprint?.toString(Charsets.UTF_8).orEmpty()
    if (!isCertificateFingerprint(certificateFingerprint) || port !in 1..65535) return null
    val host = when (address) {
        null -> return null
        is Inet4Address -> address.hostAddress
        // The interface scope of a link-local address means nothing inside a URL.
        else -> if (address.isLinkLocalAddress) return null else "[${address.hostAddress}]"
    }
    return DiscoveredPc(
        name = name?.takeIf { it.isNotBlank() } ?: DEFAULT_PC_DISPLAY_NAME,
        bridgeUrl = "https://$host:$port",
        certificateFingerprint = certificateFingerprint,
    )
}

/** Watches the local network for PCs that accept remote connections. */
class PcDiscovery(context: Context) {
    private val nsdManager =
        context.applicationContext.getSystemService(Context.NSD_SERVICE) as NsdManager

    /** Emits the currently visible PCs until the collector stops. */
    fun nearbyPcs(): Flow<List<DiscoveredPc>> = callbackFlow {
        val lock = Any()
        val visible = LinkedHashMap<String, DiscoveredPc?>()
        val pending = ArrayDeque<NsdServiceInfo>()
        var resolving = false

        fun publish() {
            trySend(visible.values.filterNotNull())
        }

        // NsdManager rejects overlapping resolve requests before Android 14.
        fun resolveNext() {
            if (resolving) return
            val next = pending.removeFirstOrNull() ?: return
            resolving = true
            val serviceName = next.serviceName
            @Suppress("DEPRECATION")
            nsdManager.resolveService(
                next,
                object : NsdManager.ResolveListener {
                    override fun onServiceResolved(info: NsdServiceInfo) = finish(info)

                    override fun onResolveFailed(info: NsdServiceInfo, errorCode: Int) = finish(null)

                    private fun finish(info: NsdServiceInfo?) = synchronized(lock) {
                        resolving = false
                        if (info != null && visible.containsKey(serviceName)) {
                            @Suppress("DEPRECATION")
                            visible[serviceName] = discoveredPc(
                                name = serviceName,
                                address = info.host,
                                port = info.port,
                                fingerprint = info.attributes[DISCOVERY_FINGERPRINT_KEY],
                            )
                            publish()
                        }
                        resolveNext()
                    }
                },
            )
        }

        val listener = object : NsdManager.DiscoveryListener {
            override fun onServiceFound(info: NsdServiceInfo) = synchronized(lock) {
                visible.putIfAbsent(info.serviceName, null)
                pending.addLast(info)
                resolveNext()
            }

            override fun onServiceLost(info: NsdServiceInfo): Unit = synchronized(lock) {
                visible.remove(info.serviceName)
                pending.removeAll { it.serviceName == info.serviceName }
                publish()
            }

            override fun onDiscoveryStarted(serviceType: String) = Unit

            override fun onDiscoveryStopped(serviceType: String) = Unit

            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                close()
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) = Unit
        }
        nsdManager.discoverServices(DISCOVERY_SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, listener)
        awaitClose {
            // Throws when discovery never started, which leaves nothing to stop.
            runCatching { nsdManager.stopServiceDiscovery(listener) }
        }
    }
}
