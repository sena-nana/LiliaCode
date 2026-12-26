package com.lilia.remote

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedReader
import java.io.IOException
import java.io.OutputStreamWriter
import java.net.HttpURLConnection
import java.net.URLEncoder
import java.util.concurrent.atomic.AtomicLong
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

internal const val REMOTE_TIMELINE_PAGE_SIZE = 80

class RemoteHttpClient(
    private val repository: RemoteDeviceStore,
) {
    private val agentRequestIds = AtomicLong(1)
    private val negotiatedAgentEndpoints = mutableSetOf<String>()
    private val agentNegotiationLock = Any()

    suspend fun bridgeStatus(pc: SavedPc): Result<RemoteBridgeStatus> = withContext(Dispatchers.IO) {
        runCatching {
            RemotePayloadParser.parseBridgeStatus(getJson("${bridgeUrl(pc)}/status", pc.certificateFingerprint))
        }
    }

    suspend fun pair(ticket: RemotePairingTicket): Result<SavedPc> = withContext(Dispatchers.IO) {
        runCatching {
            val body = JSONObject()
                .put("ticketId", ticket.ticketId)
                .put("challenge", ticket.challenge)
                .put("deviceName", android.os.Build.MODEL ?: "Android 手机")
                .put("protocolVersion", ticket.protocolVersion)
                .put(
                    "androidEndpoint",
                    JSONObject()
                        .put("endpointId", repository.deviceEndpointId())
                        .put("relayUrl", JSONObject.NULL)
                        .put("directAddresses", JSONArray()),
                )
            val response = postJson("${bridgeUrl(ticket)}/pair", body, ticket.certificateFingerprint)
            RemoteEnvelopeAdapter.throwIfError(response, "配对失败")
            val authToken = response.optString("authToken")
                .ifBlank { response.optJSONObject("auth")?.optString("token").orEmpty() }
            repository.savePairing(ticket, authToken)
        }
    }

    suspend fun listTasks(pc: SavedPc): Result<List<RemoteTaskSummary>> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = dispatch(pc, JSONObject().put("type", "tasks.list").put("limit", 80))
            RemotePayloadParser.parseTaskList(payload)
        }
    }

    suspend fun providerStatus(pc: SavedPc): Result<RemoteProviderStatus> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = dispatch(pc, JSONObject().put("type", "provider.status.read"))
            RemotePayloadParser.parseProviderStatus(payload)
        }
    }

    suspend fun resume(pc: SavedPc): Result<Boolean> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = dispatch(
                pc,
                JSONObject()
                    .put("type", "connection.resume")
                    .put("androidEndpointId", repository.deviceEndpointId()),
            )
            payload.optBoolean("accepted")
        }
    }

    suspend fun taskDetail(
        pc: SavedPc,
        taskId: String,
        timelineLimit: Int = REMOTE_TIMELINE_PAGE_SIZE,
    ): Result<RemoteTaskDetail> = withContext(Dispatchers.IO) {
        runCatching {
            val taskPayload = dispatch(pc, JSONObject().put("type", "tasks.get").put("taskId", taskId))
            val timelinePayload = dispatch(
                pc,
                JSONObject()
                    .put("type", "timeline.snapshot")
                    .put("taskId", taskId)
                    .put("limit", timelineLimit)
                    .put("direction", "latest"),
            )
            val pendingPayload = dispatch(pc, JSONObject().put("type", "interaction.pending.read").put("taskId", taskId))
            RemotePayloadParser.parseTaskDetail(taskId, taskPayload, timelinePayload, pendingPayload)
        }
    }

    suspend fun timelineBefore(
        pc: SavedPc,
        taskId: String,
        beforeCursor: String,
        timelineLimit: Int = REMOTE_TIMELINE_PAGE_SIZE,
    ): Result<RemoteTimelinePage> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = dispatch(
                pc,
                JSONObject()
                    .put("type", "timeline.snapshot")
                    .put("taskId", taskId)
                    .put("limit", timelineLimit)
                    .put("direction", "before")
                    .put("cursor", beforeCursor),
            )
            RemotePayloadParser.parseTimelinePagePayload(payload)
        }
    }

    suspend fun taskState(pc: SavedPc, taskId: String): Result<RemoteTaskState> = withContext(Dispatchers.IO) {
        runCatching {
            val taskPayload = dispatch(pc, JSONObject().put("type", "tasks.get").put("taskId", taskId))
            val pendingPayload = dispatch(pc, JSONObject().put("type", "interaction.pending.read").put("taskId", taskId))
            RemotePayloadParser.parseTaskState(taskId, taskPayload, pendingPayload)
        }
    }

    suspend fun subscribeTimeline(
        pc: SavedPc,
        taskId: String,
        afterEventId: String?,
    ): Result<List<RemoteTimelineItem>> = withContext(Dispatchers.IO) {
        runCatching {
            val request = JSONObject()
                .put("type", "timeline.subscribe")
                .put("taskId", taskId)
            if (afterEventId != null) {
                request.put("afterEventId", afterEventId)
            }
            val payload = dispatch(pc, request)
            RemotePayloadParser.parseTimelinePayload(payload)
        }
    }

    suspend fun sendMessage(
        pc: SavedPc,
        input: RemoteSendMessageInput,
    ): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            if (input.runtimeCommand == null) {
                submitAgentMessage(pc, input)
            } else {
                unlessTaken(pc, input) { dispatch(pc, input.toRequestJson()) }
            }
            Unit
        }
    }

    suspend fun interrupt(pc: SavedPc, taskId: String): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            dispatch(pc, JSONObject().put("type", "chat.interrupt").put("taskId", taskId))
            Unit
        }
    }

    suspend fun retry(
        pc: SavedPc,
        taskId: String,
        eventId: String? = null,
    ): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val request = JSONObject().put("type", "chat.retry").put("taskId", taskId)
            if (!eventId.isNullOrBlank()) {
                request.put("eventId", eventId)
            }
            dispatch(pc, request)
            Unit
        }
    }

    suspend fun resolveInteraction(
        pc: SavedPc,
        interaction: PendingInteraction,
        approve: Boolean,
        responseText: String? = null,
        selectedOptionIdsByQuestion: Map<String, List<String>> = emptyMap(),
    ): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val response = JSONObject()
                .put("taskId", interaction.taskId)
                .put("requestId", interaction.requestId)
                .put("kind", interaction.kind)
                .put(
                    "result",
                    RemoteInteractionAdapter.resultForInteraction(
                        interaction,
                        approve,
                        responseText,
                        selectedOptionIdsByQuestion,
                    ),
                )
            dispatch(pc, JSONObject().put("type", "interaction.respond").put("response", response))
            Unit
        }
    }

    suspend fun streamEvents(
        pc: SavedPc,
        taskId: String? = null,
        lastEventId: String? = null,
        readTimeoutMs: Int = 30_000,
        onEvent: (RemoteSseEvent) -> Boolean,
    ): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val query = buildList {
                if (!taskId.isNullOrBlank()) {
                    add("taskId=${URLEncoder.encode(taskId, "UTF-8")}")
                }
            }.joinToString("&")
            val url = if (query.isEmpty()) {
                "${bridgeUrl(pc)}/events"
            } else {
                "${bridgeUrl(pc)}/events?$query"
            }
            val connection = PinnedBridgeTls.open(url, pc.certificateFingerprint).apply {
                requestMethod = "GET"
                connectTimeout = 5_000
                readTimeout = readTimeoutMs
                setRequestProperty("Accept", "text/event-stream")
                if (!lastEventId.isNullOrBlank()) {
                    setRequestProperty("Last-Event-ID", lastEventId)
                }
                applyAuthHeaders(this, pc, "")
            }
            try {
                val statusCode = PinnedBridgeTls.verifyingIdentity { connection.responseCode }
                if (statusCode !in 200..299) {
                    val errorText = connection.errorStream?.let {
                        BufferedReader(it.reader(Charsets.UTF_8)).use { reader -> reader.readText() }
                    }.orEmpty()
                    val errorJson = RemoteHttpResponseAdapter.parseJson(statusCode, errorText)
                    RemoteEnvelopeAdapter.throwIfError(errorJson, "事件流连接失败")
                    error("事件流连接失败（HTTP $statusCode）")
                }
                BufferedReader(connection.inputStream.reader(Charsets.UTF_8)).use { reader ->
                    var currentId: String? = null
                    var currentEvent = "message"
                    val dataLines = mutableListOf<String>()
                    while (true) {
                        val line = reader.readLine() ?: break
                        if (line.isEmpty()) {
                            if (dataLines.isNotEmpty()) {
                                val event = RemoteSseEvent(
                                    id = currentId,
                                    eventType = currentEvent,
                                    data = dataLines.joinToString("\n"),
                                )
                                currentId = null
                                currentEvent = "message"
                                dataLines.clear()
                                if (!onEvent(event)) {
                                    break
                                }
                            }
                            continue
                        }
                        if (line.startsWith(":")) {
                            continue
                        }
                        when {
                            line.startsWith("id:") -> currentId = line.substring(3).trim()
                            line.startsWith("event:") -> currentEvent = line.substring(6).trim().ifBlank { "message" }
                            line.startsWith("data:") -> dataLines.add(line.substring(5).trimStart())
                        }
                    }
                }
            } finally {
                connection.disconnect()
            }
        }
    }

    private fun dispatch(pc: SavedPc, request: JSONObject): JSONObject {
        val envelope = RemoteEnvelopeAdapter.requestEnvelope(pc, repository.deviceEndpointId(), request)
        val response = postJson("${bridgeUrl(pc)}/dispatch", envelope, pc.certificateFingerprint, pc)
        val payload = RemoteEnvelopeAdapter.payloadOrThrow(response)
        if (shouldMarkActivePcSeen(request, payload)) {
            repository.markActivePcSeen(pc)
        }
        return payload
    }

    private fun submitAgentMessage(pc: SavedPc, input: RemoteSendMessageInput) {
        ensureAgentWireNegotiated(pc)
        val opened = dispatch(
            pc,
            JSONObject()
                .put("type", "agent.session.open")
                .put("taskId", input.taskId),
        )
        val session = opened.getJSONObject("session")
        val sessionId = session.getString("session_id")
        val expectedVersion = session.getJSONObject("cell").getLong("generation")
        val metadata = JSONObject(opened.optJSONObject("context")?.toString() ?: "{}")
            .putIfPresent("composer", input.composer)
            .putIfPresent("attachments", input.attachments)
            .putIfPresent("conversationReferences", input.conversationReferences)
            .putIfPresent("workflow", input.workflow)
            .putIfPresent("runtimeOptions", input.runtimeOptions)
        val turnId = input.turnId ?: newRemoteTurnId()
        val params = JSONObject()
            .put("session_id", sessionId)
            .put("expected_version", expectedVersion)
            .put("turn_id", turnId)
            .put(
                "messages",
                JSONArray().put(
                    JSONObject()
                        .put("role", "user")
                        .put("content", input.content)
                        .put("metadata", metadata)
                        .put("parts", JSONArray()),
                ),
            )
            .put("idempotency_key", "android:${input.taskId}:$turnId")
        unlessTaken(pc, input) {
            val accepted = agentWireValue(agentWire(pc, "submit_turn", params), "accepted")
            check(accepted.getString("session_id") == sessionId) {
                "Agent Wire accepted a different session"
            }
        }
    }

    /**
     * The PC replies when the turn is over, so a long turn or a lost connection leaves open whether
     * it took the message. The timeline tells.
     */
    private fun unlessTaken(pc: SavedPc, input: RemoteSendMessageInput, send: () -> Unit) {
        try {
            send()
        } catch (err: IOException) {
            val turnId = input.turnId ?: throw err
            val timeline = runCatching { latestTimeline(pc, input.taskId) }.getOrDefault(emptyList())
            if (timeline.none { it.isMessageOf(turnId) }) {
                throw RemoteBridgeException(UNCONFIRMED_SEND_CODE, UNCONFIRMED_SEND_MESSAGE, retryable = true)
            }
        }
    }

    private fun latestTimeline(pc: SavedPc, taskId: String): List<RemoteTimelineItem> =
        RemotePayloadParser.parseTimelinePagePayload(
            dispatch(
                pc,
                JSONObject()
                    .put("type", "timeline.snapshot")
                    .put("taskId", taskId)
                    .put("limit", REMOTE_TIMELINE_PAGE_SIZE)
                    .put("direction", "latest"),
            ),
        ).events

    private fun ensureAgentWireNegotiated(pc: SavedPc) {
        synchronized(agentNegotiationLock) {
            if (negotiatedAgentEndpoints.contains(pc.endpointId)) return
            val response = agentWire(pc, "negotiate", null)
            val negotiated = agentWireValue(response, "negotiated")
            check(negotiated.getInt("version") == 1) {
                "Desktop Agent Wire version is incompatible"
            }
            negotiatedAgentEndpoints.add(pc.endpointId)
        }
    }

    private fun agentWire(pc: SavedPc, method: String, params: JSONObject?): JSONObject {
        val request = JSONObject().put("method", method)
        if (params != null) request.put("params", params)
        val wireEnvelope = JSONObject()
            .put("request_id", agentRequestIds.getAndIncrement())
            .put(
                "hello",
                JSONObject()
                    .put("version", 1)
                    .put("required_features", JSONArray().put("monotonic-events"))
                    .put(
                        "optional_features",
                        JSONArray()
                            .put("approval-binding")
                            .put("event-resume")
                            .put("resource-ref"),
                    ),
            )
            .put("request", request)
        return dispatch(
            pc,
            JSONObject()
                .put("type", "agent.wire")
                .put("envelope", wireEnvelope),
        ).getJSONObject("envelope")
    }

    private fun agentWireValue(envelope: JSONObject, expectedType: String): JSONObject {
        val response = envelope.getJSONObject("response")
        val error = response.optJSONObject("Err")
        if (error != null) {
            throw RemoteBridgeException(
                code = error.optString("code", "agent.wire"),
                message = error.optString("message", "Agent Wire request failed"),
                retryable = error.optBoolean("retryable", false),
            )
        }
        val result = response.getJSONObject("Ok")
        check(result.getString("type") == expectedType) {
            "Unexpected Agent Wire response type"
        }
        return result.optJSONObject("value") ?: JSONObject()
    }

    private fun bridgeUrl(pc: SavedPc): String = pc.bridgeUrl.trim().trimEnd('/')

    private fun bridgeUrl(ticket: RemotePairingTicket): String = ticket.bridgeUrl.trim().trimEnd('/')

    private fun shouldMarkActivePcSeen(request: JSONObject, payload: JSONObject): Boolean {
        if (request.optString("type") != "connection.resume") return true
        return payload.optBoolean("accepted")
    }

    private fun postJson(
        url: String,
        body: JSONObject,
        certificateFingerprint: String,
        authPc: SavedPc? = null,
    ): JSONObject {
        val bodyText = body.toString()
        val connection = PinnedBridgeTls.open(url, certificateFingerprint).apply {
            requestMethod = "POST"
            connectTimeout = 5_000
            readTimeout = 30_000
            doOutput = true
            setRequestProperty("Content-Type", "application/json; charset=utf-8")
            if (authPc != null) {
                applyAuthHeaders(this, authPc, bodyText)
            }
        }
        return try {
            PinnedBridgeTls.verifyingIdentity {
                OutputStreamWriter(connection.outputStream, Charsets.UTF_8).use { writer ->
                    writer.write(bodyText)
                }
                readJsonResponse(connection)
            }
        } finally {
            connection.disconnect()
        }
    }

    private fun applyAuthHeaders(
        connection: HttpURLConnection,
        pc: SavedPc,
        bodyText: String,
    ) {
        val token = pc.authToken.trim()
        if (token.isEmpty()) return
        val timestampMs = System.currentTimeMillis().toString()
        val signature = signRemoteRequest(token, timestampMs, bodyText)
        connection.setRequestProperty("Authorization", "Bearer $token")
        connection.setRequestProperty("X-Lilia-Timestamp", timestampMs)
        connection.setRequestProperty("X-Lilia-Signature", signature)
        connection.setRequestProperty("X-Lilia-Device-Id", repository.deviceEndpointId())
    }

    private fun signRemoteRequest(token: String, timestampMs: String, bodyText: String): String {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(token.toByteArray(Charsets.UTF_8), "HmacSHA256"))
        val digest = mac.doFinal("$timestampMs.$bodyText".toByteArray(Charsets.UTF_8))
        val hex = buildString(digest.size * 2) {
            for (byte in digest) {
                val value = byte.toInt() and 0xff
                append("0123456789abcdef"[value ushr 4])
                append("0123456789abcdef"[value and 0x0f])
            }
        }
        return "sha256=$hex"
    }

    private fun getJson(url: String, certificateFingerprint: String): JSONObject {
        val connection = PinnedBridgeTls.open(url, certificateFingerprint).apply {
            requestMethod = "GET"
            connectTimeout = 5_000
            readTimeout = 10_000
        }
        return try {
            PinnedBridgeTls.verifyingIdentity { readJsonResponse(connection) }
        } finally {
            connection.disconnect()
        }
    }

    private fun readJsonResponse(connection: HttpURLConnection): JSONObject {
        val statusCode = connection.responseCode
        val stream = if (statusCode in 200..299) {
            connection.inputStream
        } else {
            connection.errorStream
        }
        val text = stream?.let {
            BufferedReader(it.reader(Charsets.UTF_8)).use { reader -> reader.readText() }
        }.orEmpty()
        return RemoteHttpResponseAdapter.parseJson(statusCode, text)
    }
}

private fun RemoteSendMessageInput.toRequestJson(): JSONObject =
    JSONObject()
        .put("type", "chat.send")
        .put("taskId", taskId)
        .put("content", content)
        .putOpt("turnId", turnId)
        .putIfPresent("composer", composer)
        .putIfPresent("attachments", attachments)
        .putIfPresent("conversationReferences", conversationReferences)
        .putIfPresent("workflow", workflow)
        .putIfPresent("runtimeCommand", runtimeCommand)
        .putIfPresent("runtimeOptions", runtimeOptions)

private fun JSONObject.putIfPresent(key: String, value: Any?): JSONObject =
    if (value == null) this else put(key, value)
