package com.lilia.remote

import com.sun.net.httpserver.HttpsConfigurator
import com.sun.net.httpserver.HttpsServer
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import java.net.InetSocketAddress
import java.security.KeyStore
import java.security.MessageDigest
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import javax.net.ssl.KeyManagerFactory
import javax.net.ssl.SSLContext

class PinnedBridgeTlsTest {
    @get:Rule
    val folder = TemporaryFolder()

    private val servers = mutableListOf<HttpsServer>()

    @After
    fun stopServers() = servers.forEach { it.stop(0) }

    @Test
    fun signedRequestsReachThePairedPc() = runBlocking {
        val signature = AtomicReference<String>()
        val (server, fingerprint) = startPc("paired") { signature.set(it) }

        val payload = RemoteHttpClient(Store).resume(pc(server, fingerprint))

        assertEquals(true, payload.getOrThrow())
        assertTrue(signature.get().startsWith("sha256="))
    }

    @Test
    fun anotherCertificateIsRefusedBeforeAnythingIsSent() = runBlocking {
        val requests = AtomicInteger()
        val (impostor, _) = startPc("impostor") { requests.incrementAndGet() }
        val (_, pairedFingerprint) = startPc("paired") {}
        val target = pc(impostor, pairedFingerprint)
        val client = RemoteHttpClient(Store)

        val failures = listOf(
            client.resume(target).exceptionOrNull(),
            client.bridgeStatus(target).exceptionOrNull(),
            client.streamEvents(target) { true }.exceptionOrNull(),
        )

        failures.forEach { failure ->
            assertEquals(PC_IDENTITY_MISMATCH_MESSAGE, failure?.message)
            // The saved PC stays: being impersonated does not end its trust.
            assertFalse(shouldClearActivePcForFailure(failure!!))
        }
        assertEquals(0, requests.get())
    }

    @Test
    fun selfSignedCertificateWithoutFingerprintIsRefused() = runBlocking {
        val requests = AtomicInteger()
        val (server, _) = startPc("unpinned") { requests.incrementAndGet() }

        assertTrue(RemoteHttpClient(Store).resume(pc(server, "")).isFailure)
        assertEquals(0, requests.get())
    }

    @Test
    fun pinnedPcIsNeverContactedInPlaintext() = runBlocking {
        val target = pc("http://127.0.0.1:1", "ab".repeat(32))

        val failure = RemoteHttpClient(Store).resume(target).exceptionOrNull()

        assertEquals(PC_IDENTITY_MISMATCH_MESSAGE, failure?.message)
    }

    private fun startPc(name: String, onRequest: (String?) -> Unit): Pair<HttpsServer, String> {
        val keyStoreFile = File(folder.root, "$name.p12")
        val keytool = ProcessBuilder(
            File(System.getProperty("java.home"), "bin/keytool").path,
            "-genkeypair", "-alias", "pc", "-dname", "CN=LiliaCode",
            "-keyalg", "EC", "-groupname", "secp256r1", "-storetype", "PKCS12",
            "-keystore", keyStoreFile.path, "-storepass", PASSWORD,
        ).redirectErrorStream(true).start()
        val output = keytool.inputStream.bufferedReader().readText()
        assertEquals(output, 0, keytool.waitFor())

        val keyStore = KeyStore.getInstance("PKCS12")
        keyStoreFile.inputStream().use { keyStore.load(it, PASSWORD.toCharArray()) }
        val keyManagers = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm())
        keyManagers.init(keyStore, PASSWORD.toCharArray())
        val context = SSLContext.getInstance("TLS")
        context.init(keyManagers.keyManagers, null, null)

        val server = HttpsServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        server.httpsConfigurator = HttpsConfigurator(context)
        server.createContext("/") { exchange ->
            exchange.requestBody.readBytes()
            onRequest(exchange.requestHeaders.getFirst("X-Lilia-Signature"))
            val body = """{"ok":true,"payload":{"accepted":true}}""".toByteArray()
            exchange.sendResponseHeaders(200, body.size.toLong())
            exchange.responseBody.use { it.write(body) }
        }
        server.start()
        servers.add(server)
        val digest = MessageDigest.getInstance("SHA-256").digest(keyStore.getCertificate("pc").encoded)
        return server to digest.joinToString("") { "%02x".format(it) }
    }

    private fun pc(server: HttpsServer, fingerprint: String): SavedPc =
        pc("https://127.0.0.1:${server.address.port}", fingerprint)

    private fun pc(bridgeUrl: String, fingerprint: String): SavedPc = SavedPc(
        endpointId = "pc-1",
        displayName = "Desk",
        protocolVersion = 1,
        pairingUri = "",
        bridgeUrl = bridgeUrl,
        lastActiveAt = 1,
        authToken = "lilia_rt_token",
        certificateFingerprint = fingerprint,
    )

    private object Store : RemoteDeviceStore {
        override fun deviceEndpointId(): String = "phone"
        override fun savePairing(ticket: RemotePairingTicket, authToken: String): SavedPc =
            error("not used")
        override fun markActivePcSeen(pc: SavedPc, now: Long): SavedPc = pc
    }

    private companion object {
        const val PASSWORD = "changeit"
    }
}
