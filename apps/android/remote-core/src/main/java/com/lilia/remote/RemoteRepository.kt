package com.lilia.remote

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.security.KeyStore
import java.util.Base64
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import org.json.JSONArray
import org.json.JSONObject

interface RemoteDeviceStore {
    fun deviceEndpointId(): String
    fun savePairing(ticket: RemotePairingTicket, authToken: String = ""): SavedPc
    fun markActivePcSeen(pc: SavedPc, now: Long = System.currentTimeMillis()): SavedPc
}

internal interface TokenCipher {
    fun encrypt(plain: String): String
    fun decrypt(stored: String): String
}

internal object PassThroughTokenCipher : TokenCipher {
    override fun encrypt(plain: String): String = plain
    override fun decrypt(stored: String): String = stored
}

internal class AndroidKeystoreTokenCipher : TokenCipher {
    override fun encrypt(plain: String): String {
        if (plain.isEmpty() || plain.startsWith(PREFIX)) return plain
        return runCatching {
            val key = getOrCreateKey() ?: return plain
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, key)
            val ivB64 = Base64.getEncoder().encodeToString(cipher.iv)
            val ctB64 = Base64.getEncoder().encodeToString(
                cipher.doFinal(plain.toByteArray(Charsets.UTF_8)),
            )
            "$PREFIX$ivB64:$ctB64"
        }.getOrDefault(plain)
    }

    override fun decrypt(stored: String): String {
        if (stored.isEmpty() || !stored.startsWith(PREFIX)) return stored
        return runCatching {
            val payload = stored.removePrefix(PREFIX)
            val sep = payload.indexOf(':')
            if (sep <= 0) return ""
            val iv = Base64.getDecoder().decode(payload.substring(0, sep))
            val ct = Base64.getDecoder().decode(payload.substring(sep + 1))
            val key = getOrCreateKey() ?: return ""
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, iv))
            String(cipher.doFinal(ct), Charsets.UTF_8)
        }.getOrDefault("")
    }

    private fun getOrCreateKey(): SecretKey? {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        (ks.getKey(KEY_ALIAS, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        gen.init(
            KeyGenParameterSpec.Builder(
                KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }

    companion object {
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val KEY_ALIAS = "lilia_remote_token_v1"
        private const val PREFIX = "enc:v1:"
    }
}

class RemoteRepository internal constructor(
    private val prefs: RemotePreferences,
    private val tokenCipher: TokenCipher = PassThroughTokenCipher,
) : RemoteDeviceStore {
    constructor(context: Context) : this(
        AndroidRemotePreferences(context.getSharedPreferences("lilia_remote", Context.MODE_PRIVATE)),
        AndroidKeystoreTokenCipher(),
    )

    init {
        forgetPairingLinks()
    }

    /** Earlier versions kept the link, with its one-time code, that a PC was paired with. */
    private fun forgetPairingLinks() {
        if (prefs.getString("active.pairingUri", null) != null) {
            prefs.edit { remove("active.pairingUri") }
        }
        val raw = prefs.getString("saved.pcs", null)?.takeIf { "\"pairingUri\"" in it } ?: return
        // The rest stays as it is: a token that cannot be decrypted right now must not be lost.
        runCatching {
            val pcs = JSONArray(raw)
            for (index in 0 until pcs.length()) pcs.optJSONObject(index)?.remove("pairingUri")
            prefs.edit { putString("saved.pcs", pcs.toString()) }
        }
    }

    override fun deviceEndpointId(): String {
        val existing = prefs.getString("device.endpointId", null)
        if (!existing.isNullOrBlank()) return existing
        val created = "android-${UUID.randomUUID()}"
        prefs.edit {
            putString("device.endpointId", created)
        }
        return created
    }

    fun activePc(): SavedPc? {
        return readActivePcFromPrefs()
    }

    fun activeTaskId(): String? =
        prefs.getString("active.taskId", null)?.takeIf { it.isNotBlank() }

    fun setActiveTaskId(taskId: String?) {
        prefs.edit {
            if (taskId.isNullOrBlank()) {
                remove("active.taskId")
            } else {
                putString("active.taskId", taskId)
            }
        }
    }

    fun savedPcs(): List<SavedPc> {
        val saved = readSavedPcs()
        if (saved.isNotEmpty()) return saved
        return readActivePcFromPrefs()?.let(::listOf).orEmpty()
    }

    override fun savePairing(ticket: RemotePairingTicket, authToken: String): SavedPc {
        val pc = SavedPc(
            endpointId = ticket.endpointId,
            displayName = ticket.pcName,
            protocolVersion = ticket.protocolVersion,
            bridgeUrl = ticket.bridgeUrl,
            lastActiveAt = System.currentTimeMillis(),
            authToken = authToken,
            certificateFingerprint = ticket.certificateFingerprint,
        )
        // Pairing replaces the credentials, so entries for the same PC at another address are dead.
        val otherPcs = savedPcs().filterNot {
            pc.certificateFingerprint.isNotBlank() && it.endpointId == pc.endpointId
        }
        val updatedSavedPcs = upsertSavedPc(otherPcs, pc)
        prefs.edit {
            putSavedPcList(updatedSavedPcs, tokenCipher)
            putActivePc(pc, tokenCipher)
            remove("active.taskId")
        }
        return pc
    }

    fun switchActivePc(pc: SavedPc, now: Long = System.currentTimeMillis()): SavedPc? {
        val saved = savedPcs()
        val selected = saved.firstOrNull { activePcConnectionMatches(it, pc) } ?: return null
        val updated = selected.copy(lastActiveAt = now)
        val updatedSavedPcs = upsertSavedPc(saved, updated)
        prefs.edit {
            putSavedPcList(updatedSavedPcs, tokenCipher)
            putActivePc(updated, tokenCipher)
        }
        return updated
    }

    override fun markActivePcSeen(pc: SavedPc, now: Long): SavedPc {
        val current = activePc()
        if (current == null || !activePcConnectionMatches(current, pc)) return pc
        val updated = current.copy(lastActiveAt = now)
        val updatedSavedPcs = upsertSavedPc(savedPcs(), updated)
        prefs.edit {
            putSavedPcList(updatedSavedPcs, tokenCipher)
            putActivePc(updated, tokenCipher)
        }
        return updated
    }

    /** Points a paired PC at the address it now uses and makes it the active one. */
    fun relocatePc(
        pc: SavedPc,
        bridgeUrl: String,
        now: Long = System.currentTimeMillis(),
    ): SavedPc? {
        val saved = savedPcs()
        val current = saved.firstOrNull { activePcConnectionMatches(it, pc) } ?: return null
        val moved = current.copy(bridgeUrl = bridgeUrl, lastActiveAt = now)
        val remaining = saved.filterNot { activePcConnectionMatches(it, current) }
        prefs.edit {
            putSavedPcList(upsertSavedPc(remaining, moved), tokenCipher)
            putActivePc(moved, tokenCipher)
        }
        return moved
    }

    fun clearActivePc() {
        prefs.edit {
            clearActivePcFields()
            remove("active.taskId")
        }
    }

    fun forgetPc(pc: SavedPc) {
        val remaining = savedPcs().filterNot {
            it.endpointId == pc.endpointId && it.bridgeUrl == pc.bridgeUrl
        }
        val active = activePc()
        prefs.edit {
            putSavedPcList(remaining, tokenCipher)
            if (active != null && activePcConnectionMatches(active, pc)) {
                clearActivePcFields()
                remove("active.taskId")
            }
        }
    }

    private fun readActivePcFromPrefs(): SavedPc? {
        val endpointId = prefs.getString("active.endpointId", null) ?: return null
        val displayName = prefs.getString("active.displayName", null) ?: DEFAULT_PC_DISPLAY_NAME
        val bridgeUrl = prefs.getString("active.bridgeUrl", null)?.takeIf { it.isNotBlank() }
            ?: run {
                clearActivePc()
                return null
            }
        val protocolVersion = prefs.getInt("active.protocolVersion", 1)
        val lastActiveAt = prefs.getLong("active.lastActiveAt", 0L)
        val authToken = tokenCipher.decrypt(prefs.getString("active.authToken", null).orEmpty())
        return SavedPc(
            endpointId = endpointId,
            displayName = displayName,
            protocolVersion = protocolVersion,
            bridgeUrl = bridgeUrl,
            lastActiveAt = lastActiveAt,
            authToken = authToken,
            certificateFingerprint = prefs.getString("active.certificateFingerprint", null).orEmpty(),
        )
    }

    private fun readSavedPcs(): List<SavedPc> {
        val raw = prefs.getString("saved.pcs", null)?.takeIf { it.isNotBlank() } ?: return emptyList()
        return runCatching {
            val array = JSONArray(raw)
            buildList {
                for (index in 0 until array.length()) {
                    val item = array.optJSONObject(index) ?: continue
                    val endpointId = item.optString("endpointId").takeIf { it.isNotBlank() } ?: continue
                    val bridgeUrl = item.optString("bridgeUrl").takeIf { it.isNotBlank() } ?: continue
                    add(
                        SavedPc(
                            endpointId = endpointId,
                            displayName = item.optString("displayName", DEFAULT_PC_DISPLAY_NAME),
                            protocolVersion = item.optInt("protocolVersion", 1),
                            bridgeUrl = bridgeUrl,
                            lastActiveAt = item.optLong("lastActiveAt", 0L),
                            authToken = tokenCipher.decrypt(item.optString("authToken", "")),
                            certificateFingerprint = item.optString("certificateFingerprint", ""),
                        ),
                    )
                }
            }
        }.getOrDefault(emptyList())
    }
}

fun activePcConnectionMatches(current: SavedPc, candidate: SavedPc): Boolean =
    current.endpointId == candidate.endpointId && current.bridgeUrl == candidate.bridgeUrl

private fun upsertSavedPc(savedPcs: List<SavedPc>, pc: SavedPc): List<SavedPc> =
    (savedPcs.filterNot { activePcConnectionMatches(it, pc) } + pc)
        .sortedByDescending { it.lastActiveAt }

private fun RemotePreferencesEditor.putActivePc(pc: SavedPc, tokenCipher: TokenCipher) {
    putString("active.endpointId", pc.endpointId)
    putString("active.displayName", pc.displayName)
    putString("active.bridgeUrl", pc.bridgeUrl)
    putInt("active.protocolVersion", pc.protocolVersion)
    putLong("active.lastActiveAt", pc.lastActiveAt)
    putString("active.authToken", tokenCipher.encrypt(pc.authToken))
    putString("active.certificateFingerprint", pc.certificateFingerprint)
}

private fun RemotePreferencesEditor.clearActivePcFields() {
    remove("active.endpointId")
    remove("active.displayName")
    remove("active.bridgeUrl")
    remove("active.protocolVersion")
    remove("active.lastActiveAt")
    remove("active.authToken")
    remove("active.certificateFingerprint")
}

private fun RemotePreferencesEditor.putSavedPcList(
    savedPcs: List<SavedPc>,
    tokenCipher: TokenCipher,
) {
    val array = JSONArray()
    savedPcs.forEach { pc ->
        array.put(
            JSONObject()
                .put("endpointId", pc.endpointId)
                .put("displayName", pc.displayName)
                .put("protocolVersion", pc.protocolVersion)
                .put("bridgeUrl", pc.bridgeUrl)
                .put("lastActiveAt", pc.lastActiveAt)
                .put("authToken", tokenCipher.encrypt(pc.authToken))
                .put("certificateFingerprint", pc.certificateFingerprint),
        )
    }
    putString("saved.pcs", array.toString())
}

internal interface RemotePreferences {
    fun getString(key: String, defaultValue: String?): String?
    fun getInt(key: String, defaultValue: Int): Int
    fun getLong(key: String, defaultValue: Long): Long
    fun edit(block: RemotePreferencesEditor.() -> Unit)
}

internal interface RemotePreferencesEditor {
    fun putString(key: String, value: String?)
    fun putInt(key: String, value: Int)
    fun putLong(key: String, value: Long)
    fun remove(key: String)
}

private class AndroidRemotePreferences(
    private val prefs: SharedPreferences,
) : RemotePreferences {
    override fun getString(key: String, defaultValue: String?): String? =
        prefs.getString(key, defaultValue)

    override fun getInt(key: String, defaultValue: Int): Int =
        prefs.getInt(key, defaultValue)

    override fun getLong(key: String, defaultValue: Long): Long =
        prefs.getLong(key, defaultValue)

    override fun edit(block: RemotePreferencesEditor.() -> Unit) {
        val editor = prefs.edit()
        AndroidRemotePreferencesEditor(editor).block()
        editor.apply()
    }
}

private class AndroidRemotePreferencesEditor(
    private val editor: SharedPreferences.Editor,
) : RemotePreferencesEditor {
    override fun putString(key: String, value: String?) {
        if (value == null) {
            editor.remove(key)
        } else {
            editor.putString(key, value)
        }
    }

    override fun putInt(key: String, value: Int) {
        editor.putInt(key, value)
    }

    override fun putLong(key: String, value: Long) {
        editor.putLong(key, value)
    }

    override fun remove(key: String) {
        editor.remove(key)
    }
}
