package com.lilia.remote

import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.security.cert.Certificate
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import javax.net.ssl.HostnameVerifier
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLPeerUnverifiedException
import javax.net.ssl.X509TrustManager

internal const val PC_IDENTITY_MISMATCH_MESSAGE = "无法确认这台电脑的身份，请重新配对。"

/** Error code for a PC that answered with another certificate than the one paired with. */
internal const val PC_IDENTITY_MISMATCH_CODE = "pcIdentityMismatch"

private val FINGERPRINT_PATTERN = Regex("[0-9a-f]{64}")

internal fun isCertificateFingerprint(value: String): Boolean = FINGERPRINT_PATTERN.matches(value)

/**
 * Opens connections to a paired PC.
 *
 * The PC's certificate is self-signed and names no address, so the fingerprint from the pairing
 * link replaces both the certificate authority and the host name check.
 */
internal object PinnedBridgeTls {
    fun open(url: String, certificateFingerprint: String): HttpURLConnection {
        val connection = URL(url).openConnection() as HttpURLConnection
        if (certificateFingerprint.isBlank()) return connection
        // A pinned PC must never be contacted without encryption.
        val secure = connection as? HttpsURLConnection
            ?: throw IllegalStateException(PC_IDENTITY_MISMATCH_MESSAGE)
        val context = SSLContext.getInstance("TLS")
        context.init(null, arrayOf(PinnedTrustManager(certificateFingerprint)), null)
        secure.sslSocketFactory = context.socketFactory
        secure.hostnameVerifier = HostnameVerifier { _, session ->
            try {
                matches(session.peerCertificates.firstOrNull(), certificateFingerprint)
            } catch (_: SSLPeerUnverifiedException) {
                false
            }
        }
        return connection
    }

    /** Runs [block], reporting a refused certificate as a [RemoteBridgeException]. */
    inline fun <T> verifyingIdentity(block: () -> T): T =
        try {
            block()
        } catch (err: java.io.IOException) {
            if (generateSequence<Throwable>(err) { it.cause }.any { it is PinMismatchException }) {
                throw RemoteBridgeException(PC_IDENTITY_MISMATCH_CODE, PC_IDENTITY_MISMATCH_MESSAGE)
            }
            throw err
        }

    private fun matches(certificate: Certificate?, fingerprint: String): Boolean {
        if (certificate == null) return false
        val digest = MessageDigest.getInstance("SHA-256").digest(certificate.encoded)
        val actual = digest.joinToString("") { "%02x".format(it) }
        return MessageDigest.isEqual(actual.toByteArray(), fingerprint.toByteArray())
    }

    internal class PinMismatchException : CertificateException(PC_IDENTITY_MISMATCH_MESSAGE)

    private class PinnedTrustManager(private val fingerprint: String) : X509TrustManager {
        override fun checkServerTrusted(chain: Array<out X509Certificate>?, authType: String?) {
            if (!matches(chain?.firstOrNull(), fingerprint)) throw PinMismatchException()
        }

        override fun checkClientTrusted(chain: Array<out X509Certificate>?, authType: String?) {
            throw CertificateException("client certificates are not accepted")
        }

        override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
    }
}
