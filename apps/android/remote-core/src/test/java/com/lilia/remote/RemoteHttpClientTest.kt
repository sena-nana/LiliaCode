package com.lilia.remote

import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpServer
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetSocketAddress
import java.util.concurrent.atomic.AtomicReference

class RemoteHttpClientTest {
    private val servers = mutableListOf<HttpServer>()

    @After
    fun stopServers() {
        servers.forEach { it.stop(0) }
        servers.clear()
    }

    @Test
    fun bridgeStatusReadsLanBridgeStatus() = runBlocking {
        val server = startBridge { exchange ->
            assertEquals("GET", exchange.requestMethod)
            assertEquals("/status", exchange.requestURI.path)
            exchange.respond(
                """
                {
                  "ok": true,
                  "status": {
                    "hostEnabled": true,
                    "state": "listening",
                    "pcName": "Desk"
                  }
                }
                """.trimIndent(),
            )
        }

        val status = RemoteHttpClient(FakeDeviceStore())
            .bridgeStatus(savedPc(server))
            .getOrThrow()

        assertEquals(true, status.hostEnabled)
        assertEquals("listening", status.state)
        assertEquals("Desk", status.pcName)
    }

    @Test
    fun pairPostsTicketAndStableAndroidEndpoint() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/pair", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond("""{ "ok": true, "peer": { "id": "peer-1" } }""")
        }
        val ticket = RemotePairingTicket(
            protocolVersion = 1,
            ticketId = "ticket-1",
            challenge = "challenge-1",
            endpointId = "pc-endpoint",
            pcName = "Desk",
            bridgeUrl = bridgeUrl(server),
            rawUri = "lilia-remote://pair?v=1",
        )

        val pc = RemoteHttpClient(FakeDeviceStore())
            .pair(ticket)
            .getOrThrow()

        val body = requestBody.get()
        assertNotNull(body)
        assertEquals("ticket-1", body.getString("ticketId"))
        assertEquals("challenge-1", body.getString("challenge"))
        assertEquals("android-device-1", body.getJSONObject("androidEndpoint").getString("endpointId"))
        assertEquals("pc-endpoint", pc.endpointId)
    }

    @Test
    fun pairPreservesStructuredBridgeErrorCode() = runBlocking {
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/pair", exchange.requestURI.path)
            exchange.respond(
                """
                {
                  "ok": false,
                  "error": {
                    "code": "invalidRequest",
                    "message": "pairing ticket expired",
                    "retryable": false
                  }
                }
                """.trimIndent(),
            )
        }
        val ticket = RemotePairingTicket(
            protocolVersion = 1,
            ticketId = "ticket-1",
            challenge = "challenge-1",
            endpointId = "pc-endpoint",
            pcName = "Desk",
            bridgeUrl = bridgeUrl(server),
            rawUri = "lilia-remote://pair?v=1",
        )

        val err = RemoteHttpClient(FakeDeviceStore())
            .pair(ticket)
            .exceptionOrNull()

        assertTrue(err is RemoteBridgeException)
        assertEquals("invalidRequest", (err as RemoteBridgeException).code)
        assertEquals("pairing ticket expired", err.message)
    }

    @Test
    fun listTasksDispatchesTrustedDeviceEnvelope() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "tasks.list",
                    "tasks": [
                      {
                        "taskId": "task-1",
                        "title": "Remote task",
                        "projectName": "Lilia",
                        "status": "running",
                        "createdAt": 1710000000000
                      }
                    ]
                  }
                }
                """.trimIndent(),
            )
        }

        val store = FakeDeviceStore()
        val pc = savedPc(server)
        val tasks = RemoteHttpClient(store)
            .listTasks(pc)
            .getOrThrow()

        val envelope = requestBody.get()
        assertNotNull(envelope)
        assertEquals("android-device-1", envelope.getString("deviceId"))
        assertEquals("tasks.list", envelope.getJSONObject("request").getString("type"))
        assertEquals(1, tasks.size)
        assertEquals("Remote task", tasks[0].title)
        assertEquals("running", tasks[0].status)
        assertEquals(listOf(pc.endpointId), store.seenEndpointIds)
    }

    @Test
    fun resumeDispatchesStableAndroidEndpointId() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "connection.resume",
                    "accepted": true,
                    "peer": { "id": "peer-1" }
                  }
                }
                """.trimIndent(),
            )
        }

        val store = FakeDeviceStore()
        val pc = savedPc(server)
        val accepted = RemoteHttpClient(store)
            .resume(pc)
            .getOrThrow()

        val envelope = requestBody.get()
        val request = envelope.getJSONObject("request")
        assertEquals(true, accepted)
        assertEquals("android-device-1", envelope.getString("deviceId"))
        assertEquals("connection.resume", request.getString("type"))
        assertEquals("android-device-1", request.getString("androidEndpointId"))
        assertEquals(listOf(pc.endpointId), store.seenEndpointIds)
    }

    @Test
    fun resumeReturnsFalseWhenDesktopDoesNotAcceptDevice() = runBlocking {
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "connection.resume",
                    "accepted": false,
                    "peer": null
                  }
                }
                """.trimIndent(),
            )
        }

        val store = FakeDeviceStore()
        val accepted = RemoteHttpClient(store)
            .resume(savedPc(server))
            .getOrThrow()

        assertEquals(false, accepted)
        assertEquals(emptyList<String>(), store.seenEndpointIds)
    }

    @Test
    fun providerStatusDispatchesProviderStatusReadRequest() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "provider.status",
                    "backend": "codex",
                    "ready": false
                  }
                }
                """.trimIndent(),
            )
        }

        val status = RemoteHttpClient(FakeDeviceStore())
            .providerStatus(savedPc(server))
            .getOrThrow()

        val request = requestBody.get().getJSONObject("request")
        assertEquals("provider.status.read", request.getString("type"))
        assertEquals("codex", status.backend)
        assertEquals(false, status.ready)
    }

    @Test
    fun dispatchPreservesUnauthorizedErrorCode() = runBlocking {
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            exchange.respond(
                """
                {
                  "ok": false,
                  "error": {
                    "code": "unauthorized",
                    "message": "Android device is no longer trusted",
                    "retryable": false
                  }
                }
                """.trimIndent(),
            )
        }

        val err = RemoteHttpClient(FakeDeviceStore())
            .listTasks(savedPc(server))
            .exceptionOrNull()

        assertTrue(err is RemoteBridgeException)
        assertEquals("unauthorized", (err as RemoteBridgeException).code)
        assertEquals("Android device is no longer trusted", err.message)
    }

    @Test
    fun dispatchHandlesHttpErrorWithoutBodyAsEmptyResponse() = runBlocking {
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            exchange.respondEmpty(500)
        }

        val err = RemoteHttpClient(FakeDeviceStore())
            .listTasks(savedPc(server))
            .exceptionOrNull()

        assertEquals("远控桥接返回空响应（HTTP 500）。", err?.message)
    }

    @Test
    fun taskDetailDispatchesTaskTimelineAndPendingRequests() = runBlocking {
        val requests = mutableListOf<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            val envelope = JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText())
            val request = envelope.getJSONObject("request")
            requests.add(request)
            val payload = when (request.getString("type")) {
                "tasks.get" -> """
                    {
                      "type": "tasks.get",
                      "task": {
                        "taskId": "task-1",
                        "title": "Remote task",
                        "status": "running",
                        "dependsOn": ["dep-1"],
                        "createdAt": 1710000000000
                      },
                      "runtime": { "phase": "running" }
                    }
                """.trimIndent()
                "timeline.snapshot" -> """
                    {
                      "type": "timeline.snapshot",
                      "taskId": "task-1",
                      "events": [
                        {
                          "id": "event-1",
                          "kind": "assistant_message",
                          "summary": "Working",
                          "status": "completed"
                        }
                      ]
                    }
                """.trimIndent()
                "interaction.pending.read" -> """
                    {
                      "type": "interaction.pending",
                      "interactions": []
                    }
                """.trimIndent()
                else -> error("unexpected request type ${request.getString("type")}")
            }
            exchange.respond("""{ "ok": true, "payload": $payload }""")
        }

        val detail = RemoteHttpClient(FakeDeviceStore())
            .taskDetail(savedPc(server), "task-1")
            .getOrThrow()

        assertEquals("task-1", detail.task.taskId)
        assertEquals(listOf("dep-1"), detail.task.dependsOn)
        assertEquals("running", detail.runtimePhase)
        assertEquals(3, requests.size)
	        assertEquals("tasks.get", requests[0].getString("type"))
	        assertEquals("timeline.snapshot", requests[1].getString("type"))
	        assertEquals(REMOTE_TIMELINE_PAGE_SIZE, requests[1].getInt("limit"))
	        assertEquals("latest", requests[1].getString("direction"))
	        assertEquals("interaction.pending.read", requests[2].getString("type"))
        requests.forEach { request ->
            assertEquals("task-1", request.getString("taskId"))
	    }

	    @Test
	    fun timelineBeforeDispatchesCursorAndLimit() = runBlocking {
	        val requestBody = AtomicReference<JSONObject>()
	        val server = startBridge { exchange ->
	            assertEquals("POST", exchange.requestMethod)
	            assertEquals("/dispatch", exchange.requestURI.path)
	            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
	            exchange.respond(
	                """
	                {
	                  "ok": true,
	                  "payload": {
	                    "type": "timeline.snapshot",
	                    "taskId": "task-1",
	                    "events": [
	                      {
	                        "id": "event-0",
	                        "kind": "message",
	                        "summary": "Older",
	                        "status": "completed"
	                      }
	                    ],
	                    "page": {
	                      "beforeCursor": null,
	                      "afterCursor": "after-0",
	                      "hasMoreBefore": false,
	                      "hasMoreAfter": true
	                    }
	                  }
	                }
	                """.trimIndent(),
	            )
	        }

	        val page = RemoteHttpClient(FakeDeviceStore())
	            .timelineBefore(savedPc(server), "task-1", "before-1")
	            .getOrThrow()

	        val request = requestBody.get().getJSONObject("request")
	        assertEquals("timeline.snapshot", request.getString("type"))
	        assertEquals("task-1", request.getString("taskId"))
	        assertEquals(REMOTE_TIMELINE_PAGE_SIZE, request.getInt("limit"))
	        assertEquals("before", request.getString("direction"))
	        assertEquals("before-1", request.getString("cursor"))
	        assertEquals(listOf("event-0"), page.events.map { it.id })
	        assertFalse(page.hasMoreBefore)
	        assertTrue(page.hasMoreAfter)
	    }
    }

    @Test
    fun subscribeTimelineDispatchesAfterEventId() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "timeline.subscribe",
                    "taskId": "task-1",
                    "events": [
                      {
                        "id": "event-2",
                        "kind": "assistant_message",
                        "summary": "Updated",
                        "status": "completed"
                      }
                    ]
                  }
                }
                """.trimIndent(),
            )
        }

        val timeline = RemoteHttpClient(FakeDeviceStore())
            .subscribeTimeline(savedPc(server), "task-1", "event-1")
            .getOrThrow()

        val request = requestBody.get().getJSONObject("request")
        assertEquals("timeline.subscribe", request.getString("type"))
        assertEquals("task-1", request.getString("taskId"))
        assertEquals("event-1", request.getString("afterEventId"))
        assertEquals(1, timeline.size)
        assertEquals("event-2", timeline[0].id)
        assertEquals("Updated", timeline[0].summary)
    }

    @Test
    fun sendMessageNegotiatesAndSubmitsThroughTaskBoundAgentWireSession() = runBlocking {
        val requests = mutableListOf<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            val request = JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText())
                .getJSONObject("request")
            requests.add(request)
            val payload = when {
                request.getString("type") == "agent.session.open" -> """
                    {
                      "type": "agent.session.open",
                      "taskId": "task-1",
                      "session": {
                        "session_id": "native-task-1",
                        "profile_id": "mutsuki.reference.coding-agent",
                        "messages": [],
                        "turn_count": 0,
                        "resource": {
                          "ref_id": "session-ref",
                          "kind": "mutsuki.agent.session",
                          "schema": "mutsuki.agent.session@1",
                          "owner_plugin_id": "lilia.native-agent-wire",
                          "generation": 1
                        },
                        "cell": {
                          "cell_id": "session-cell",
                          "resource_kind": "mutsuki.agent.session",
                          "owner_plugin_id": "lilia.native-agent-wire",
                          "schema": "mutsuki.agent.session@1",
                          "generation": 1,
                          "health": "ready",
                          "reload_policy": "compatible_without_leases"
                        }
                      },
                      "context": {
                        "workspace": {
                          "workspace_id": "lilia.task:task-1",
                          "folders": ["/workspace"],
                          "metadata": {}
                        }
                      }
                    }
                """.trimIndent()
                request.getJSONObject("envelope")
                    .getJSONObject("request")
                    .getString("method") == "negotiate" -> """
                    {
                      "type": "agent.wire",
                      "envelope": {
                        "request_id": 1,
                        "response": {
                          "Ok": {
                            "type": "negotiated",
                            "value": {
                              "version": 1,
                              "enabled_features": ["monotonic-events"]
                            }
                          }
                        }
                      }
                    }
                """.trimIndent()
                else -> """
                    {
                      "type": "agent.wire",
                      "envelope": {
                        "request_id": 2,
                        "response": {
                          "Ok": {
                            "type": "accepted",
                            "value": {
                              "session_id": "native-task-1",
                              "version": 2
                            }
                          }
                        }
                      }
                    }
                """.trimIndent()
            }
            exchange.respond("""{ "ok": true, "payload": $payload }""")
        }

        RemoteHttpClient(FakeDeviceStore())
            .sendMessage(
                savedPc(server),
                RemoteSendMessageInput(
                    taskId = "task-1",
                    content = "Continue from Android",
                ),
            )
            .getOrThrow()

        assertEquals(
            listOf("agent.wire", "agent.session.open", "agent.wire"),
            requests.map { it.getString("type") },
        )
        val submit = requests[2]
            .getJSONObject("envelope")
            .getJSONObject("request")
        assertEquals("submit_turn", submit.getString("method"))
        val params = submit.getJSONObject("params")
        assertEquals("native-task-1", params.getString("session_id"))
        assertEquals(1L, params.getLong("expected_version"))
        val message = params.getJSONArray("messages").getJSONObject(0)
        assertEquals("user", message.getString("role"))
        assertEquals("Continue from Android", message.getString("content"))
        assertEquals(
            "/workspace",
            message.getJSONObject("metadata")
                .getJSONObject("workspace")
                .getJSONArray("folders")
                .getString(0),
        )
    }

    @Test
    fun messageWhoseReplyIsLostIsTakenWhenTheTimelineShowsIt() = runBlocking {
        val turnId = newRemoteTurnId()
        val sent = RemoteSendMessageInput(taskId = "task-1", content = "Continue from Android", turnId = turnId)
        for (shown in listOf(turnId, "another-turn")) {
            val result = RemoteHttpClient(FakeDeviceStore())
                .sendMessage(savedPc(startBridgeThatLosesReplies(shown)), sent)

            assertEquals(shown == turnId, result.isSuccess)
            assertEquals(shown != turnId, isUnconfirmedSend(result.exceptionOrNull()))
        }
    }

    @Test
    fun lostReplyToSomethingWithoutANameIsAnOrdinaryFailure() = runBlocking {
        val inputs = listOf(
            RemoteSendMessageInput(taskId = "task-1", content = "Continue from Android"),
            RemoteSendMessageInput(
                taskId = "task-1",
                content = "",
                runtimeCommand = RemoteRuntimeCommandAdapter.processKill(),
            ),
        )
        for (input in inputs) {
            val result = RemoteHttpClient(FakeDeviceStore())
                .sendMessage(savedPc(startBridgeThatLosesReplies("another-turn")), input)

            assertTrue(result.isFailure)
            assertFalse(isUnconfirmedSend(result.exceptionOrNull()))
        }
    }

    @Test
    fun refusedMessageFailsWithTheWordsOfThePc() = runBlocking {
        val refusal = "请先答复等待中的请求"
        val server = startBridge { exchange ->
            exchange.respond(
                """{ "ok": false, "error": { "code": "invalidRequest", "message": "$refusal", "retryable": false } }""",
                400,
            )
        }

        val result = RemoteHttpClient(FakeDeviceStore()).sendMessage(
            savedPc(server),
            RemoteSendMessageInput(taskId = "task-1", content = "Continue from Android"),
        )

        assertEquals(refusal, result.exceptionOrNull()?.message)
    }

    private fun startBridgeThatLosesReplies(shownMessageId: String): HttpServer = startBridge { exchange ->
        val request = JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()).getJSONObject("request")
        val method = request.optJSONObject("envelope")?.getJSONObject("request")?.getString("method")
        val payload = when {
            method == "submit_turn" || request.getString("type") == "chat.send" -> null
            method == "negotiate" ->
                """{ "envelope": { "response": { "Ok": { "type": "negotiated", "value": { "version": 1 } } } } }"""
            request.getString("type") == "agent.session.open" ->
                """{ "session": { "session_id": "session-1", "cell": { "generation": 1 } } }"""
            else -> """
                {
                  "events": [{
                    "id": "event-1",
                    "kind": "message",
                    "turnId": "turn-1",
                    "payload": {
                      "role": "user",
                      "content": "Continue from Android",
                      "messageId": "$shownMessageId"
                    }
                  }]
                }
            """.trimIndent()
        }
        if (payload == null) exchange.close() else exchange.respond("""{ "ok": true, "payload": $payload }""")
    }

    @Test
    fun sendMessageDispatchesRuntimeCommandWhenPresent() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "chat.send",
                    "result": { "accepted": true }
                  }
                }
                """.trimIndent(),
            )
        }
        val runtimeCommand = RemoteRuntimeCommandAdapter.sessionFork(
            RemoteBranchAnchor("turn-source", RemoteSessionForkMode.FORK),
        )

        RemoteHttpClient(FakeDeviceStore())
            .sendMessage(
                savedPc(server),
                RemoteSendMessageInput(
                    taskId = "task-1",
                    content = "Continue from Android",
                    runtimeCommand = runtimeCommand,
                ),
            )
            .getOrThrow()

        val command = requestBody.get()
            .getJSONObject("request")
            .getJSONObject("runtimeCommand")
        assertSessionForkCommand(command, "turn-source", "fork")
    }

    @Test
    fun sendMessageDispatchesCompleteOptionalInputShape() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "chat.send",
                    "result": { "accepted": true }
                  }
                }
                """.trimIndent(),
            )
        }
        val composer = JSONObject()
            .put("taskId", "task-1")
            .put("text", "Continue from Android")
        val attachments = JSONArray()
            .put(JSONObject().put("kind", "file").put("path", "README.md"))
        val conversationReferences = JSONArray()
            .put(JSONObject().put("taskId", "task-0").put("eventId", "event-0"))
        val workflow = JSONObject()
            .put("kind", "lilia_review")
            .put("scope", "changed")
        val runtimeCommand = RemoteRuntimeCommandAdapter.sessionFork(
            RemoteBranchAnchor("turn-source", RemoteSessionForkMode.CONTINUE),
        )
        val runtimeOptions = JSONObject()
            .put("common", JSONObject().put("model", "auto"))

        RemoteHttpClient(FakeDeviceStore())
            .sendMessage(
                savedPc(server),
                RemoteSendMessageInput(
                    taskId = "task-1",
                    content = "Continue from Android",
                    composer = composer,
                    attachments = attachments,
                    conversationReferences = conversationReferences,
                    workflow = workflow,
                    runtimeCommand = runtimeCommand,
                    runtimeOptions = runtimeOptions,
                ),
            )
            .getOrThrow()

        val request = requestBody.get().getJSONObject("request")
        assertEquals("chat.send", request.getString("type"))
        assertEquals("task-1", request.getString("taskId"))
        assertEquals("Continue from Android", request.getString("content"))
        assertEquals("Continue from Android", request.getJSONObject("composer").getString("text"))
        assertEquals("README.md", request.getJSONArray("attachments").getJSONObject(0).getString("path"))
        assertEquals(
            "task-0",
            request.getJSONArray("conversationReferences").getJSONObject(0).getString("taskId"),
        )
        assertEquals("lilia_review", request.getJSONObject("workflow").getString("kind"))
        assertSessionForkCommand(request.getJSONObject("runtimeCommand"), "turn-source", "continue")
        assertEquals("auto", request.getJSONObject("runtimeOptions").getJSONObject("common").getString("model"))
    }

    @Test
    fun sendMessageDispatchesProcessSessionRuntimeCommand() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "chat.send",
                    "result": { "accepted": true }
                  }
                }
                """.trimIndent(),
            )
        }

        RemoteHttpClient(FakeDeviceStore())
            .sendMessage(
                savedPc(server),
                RemoteSendMessageInput(
                    taskId = "task-1",
                    content = "",
                    runtimeCommand = RemoteRuntimeCommandAdapter.processWriteStdin("q"),
                ),
            )
            .getOrThrow()

        val request = requestBody.get().getJSONObject("request")
        assertEquals("chat.send", request.getString("type"))
        assertEquals("task-1", request.getString("taskId"))
        assertEquals("", request.getString("content"))
        val command = request.getJSONObject("runtimeCommand")
        assertEquals("process_session", command.getString("type"))
        assertEquals("write_stdin", command.getString("action"))
        assertEquals("q", command.getString("stdin"))
    }

    @Test
    fun interruptDispatchesChatInterruptRequest() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "chat.interrupt",
                    "result": { "interrupted": true }
                  }
                }
                """.trimIndent(),
            )
        }

        RemoteHttpClient(FakeDeviceStore())
            .interrupt(savedPc(server), "task-1")
            .getOrThrow()

        val request = requestBody.get().getJSONObject("request")
        assertEquals("chat.interrupt", request.getString("type"))
        assertEquals("task-1", request.getString("taskId"))
    }

    @Test
    fun retryDispatchesChatRetryRequest() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "chat.retry",
                    "result": { "dispatch": "started" }
                  }
                }
                """.trimIndent(),
            )
        }

        RemoteHttpClient(FakeDeviceStore())
            .retry(savedPc(server), "task-1")
            .getOrThrow()

        val request = requestBody.get().getJSONObject("request")
        assertEquals("chat.retry", request.getString("type"))
        assertEquals("task-1", request.getString("taskId"))
        assertFalse(request.has("eventId"))
    }

    @Test
    fun retryDispatchesSelectedTimelineEventId() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "chat.retry",
                    "result": { "dispatch": "started" }
                  }
                }
                """.trimIndent(),
            )
        }

        RemoteHttpClient(FakeDeviceStore())
            .retry(savedPc(server), "task-1", "error-1")
            .getOrThrow()

        val request = requestBody.get().getJSONObject("request")
        assertEquals("chat.retry", request.getString("type"))
        assertEquals("task-1", request.getString("taskId"))
        assertEquals("error-1", request.getString("eventId"))
    }

    @Test
    fun resolveInteractionDispatchesStableTaskId() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "interaction.respond",
                    "accepted": true
                  }
                }
                """.trimIndent(),
            )
        }
        val interaction = PendingInteraction(
            taskId = "task-1",
            requestId = "request-1",
            kind = "tool_consent",
            backend = "codex",
            title = "Pending",
            body = "Body",
            approveLabel = "Approve",
            declineLabel = "Decline",
            raw = JSONObject()
                .put("requestId", "request-1")
                .put("kind", "tool_consent")
                .put("payload", JSONObject()),
        )

        RemoteHttpClient(FakeDeviceStore())
            .resolveInteraction(savedPc(server), interaction, approve = true)
            .getOrThrow()

        val request = requestBody.get().getJSONObject("request")
        val response = request.getJSONObject("response")
        val result = response.getJSONObject("result")
        assertEquals("interaction.respond", request.getString("type"))
        assertEquals("task-1", response.getString("taskId"))
        assertEquals("request-1", response.getString("requestId"))
        assertEquals("task-1", result.getString("taskId"))
        assertEquals("allow", result.getString("decision"))
    }

    @Test
    fun resolveInteractionDispatchesTypedAskUserAnswer() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "interaction.respond",
                    "accepted": true
                  }
                }
                """.trimIndent(),
            )
        }
        val interaction = PendingInteraction(
            taskId = "task-1",
            requestId = "request-1",
            kind = "ask_user",
            backend = "codex",
            title = "Question",
            body = "What next?",
            approveLabel = "Answer",
            declineLabel = "Decline",
            raw = JSONObject(
                """
                {
                  "requestId": "request-1",
                  "kind": "ask_user",
                  "payload": {
                    "questions": [
                      { "id": "reply", "question": "What next?" }
                    ]
                  }
                }
                """.trimIndent(),
            ),
        )

        RemoteHttpClient(FakeDeviceStore())
            .resolveInteraction(savedPc(server), interaction, approve = true, responseText = "Continue from Android")
            .getOrThrow()

        val result = requestBody.get()
            .getJSONObject("request")
            .getJSONObject("response")
            .getJSONObject("result")
        assertEquals(false, result.getBoolean("cancelled"))
        assertEquals(
            "Continue from Android",
            result.getJSONObject("answers").getJSONObject("reply").getString("value"),
        )
    }

    @Test
    fun resolveInteractionDispatchesSelectedAskUserOption() = runBlocking {
        val requestBody = AtomicReference<JSONObject>()
        val server = startBridge { exchange ->
            assertEquals("POST", exchange.requestMethod)
            assertEquals("/dispatch", exchange.requestURI.path)
            requestBody.set(JSONObject(exchange.requestBody.reader(Charsets.UTF_8).readText()))
            exchange.respond(
                """
                {
                  "ok": true,
                  "payload": {
                    "type": "interaction.respond",
                    "accepted": true
                  }
                }
                """.trimIndent(),
            )
        }
        val interaction = PendingInteraction(
            taskId = "task-1",
            requestId = "request-1",
            kind = "ask_user",
            backend = "codex",
            title = "Question",
            body = "Choose one",
            approveLabel = "Answer",
            declineLabel = "Decline",
            raw = JSONObject(
                """
                {
                  "requestId": "request-1",
                  "kind": "ask_user",
                  "payload": {
                    "questions": [
                      {
                        "id": "choice",
                        "mode": "single",
                        "options": [
                          { "id": "first" },
                          { "id": "second" }
                        ]
                      }
                    ]
                  }
                }
                """.trimIndent(),
            ),
        )

        RemoteHttpClient(FakeDeviceStore())
            .resolveInteraction(
                savedPc(server),
                interaction,
                approve = true,
                selectedOptionIdsByQuestion = mapOf("choice" to listOf("second")),
            )
            .getOrThrow()

        val result = requestBody.get()
            .getJSONObject("request")
            .getJSONObject("response")
            .getJSONObject("result")
        assertEquals("second", result.getJSONObject("answers").getJSONObject("choice").getString("value"))
    }

    @Test
    fun pairPersistsIssuedAuthTokenAndDispatchSendsBearerAndHmacHeaders() = runBlocking {
        val capturedAuth = AtomicReference<String>()
        val capturedTs = AtomicReference<String>()
        val capturedSig = AtomicReference<String>()
        val capturedDevice = AtomicReference<String>()
        val capturedBody = AtomicReference<String>()
        val server = startBridge { exchange ->
            when (exchange.requestURI.path) {
                "/pair" -> exchange.respond(
                    """
                    {
                      "ok": true,
                      "device": { "deviceId": "android-device-1", "deviceName": "Pixel", "pairedAtUnixMs": 1, "lastSeenUnixMs": 1 },
                      "authToken": "lilia_rt_test_secret_token_0123456789"
                    }
                    """.trimIndent(),
                )
                "/dispatch" -> {
                    capturedAuth.set(exchange.requestHeaders.getFirst("Authorization"))
                    capturedTs.set(exchange.requestHeaders.getFirst("X-Lilia-Timestamp"))
                    capturedSig.set(exchange.requestHeaders.getFirst("X-Lilia-Signature"))
                    capturedDevice.set(exchange.requestHeaders.getFirst("X-Lilia-Device-Id"))
                    capturedBody.set(exchange.requestBody.reader(Charsets.UTF_8).readText())
                    exchange.respond("""{ "ok": true, "payload": { "type": "tasks.list", "tasks": [] } }""")
                }
                else -> exchange.respond("""{ "ok": false, "error": { "code": "notFound", "message": "not found", "retryable": false } }""", 404)
            }
        }

        val ticket = RemotePairingTicket(
            protocolVersion = 1,
            ticketId = "ticket-1",
            challenge = "challenge-1",
            endpointId = "pc-endpoint",
            pcName = "Desk",
            bridgeUrl = bridgeUrl(server),
            rawUri = "lilia-remote://pair?v=1",
        )
        val client = RemoteHttpClient(FakeDeviceStore())
        val paired = client.pair(ticket).getOrThrow()
        assertEquals("lilia_rt_test_secret_token_0123456789", paired.authToken)

        client.listTasks(paired).getOrThrow()
        assertEquals("Bearer lilia_rt_test_secret_token_0123456789", capturedAuth.get())
        assertEquals("android-device-1", capturedDevice.get())
        assertTrue(capturedTs.get().toLong() > 0L)
        assertTrue(capturedSig.get().startsWith("sha256="))
        assertEquals(64 + "sha256=".length, capturedSig.get().length)
        assertTrue(capturedBody.get().contains("tasks.list"))
    }

    @Test
    fun streamEventsAuthenticatesAndParsesSseFrames() = runBlocking {
        val capturedAuth = AtomicReference<String>()
        val server = startBridge { exchange ->
            assertEquals("GET", exchange.requestMethod)
            assertEquals("/events", exchange.requestURI.path)
            capturedAuth.set(exchange.requestHeaders.getFirst("Authorization"))
            val body = (
                "event: connected\n" +
                    "data: {\"deviceId\":\"android-device-1\"}\n\n" +
                    ": keep-alive\n\n" +
                    "id: 7\n" +
                    "event: task.updated\n" +
                    "data: {\"taskId\":\"task-9\",\"status\":\"running\"}\n\n"
                ).toByteArray(Charsets.UTF_8)
            exchange.responseHeaders.add("Content-Type", "text/event-stream; charset=utf-8")
            exchange.sendResponseHeaders(200, body.size.toLong())
            exchange.responseBody.use { it.write(body) }
        }

        val pc = savedPc(server).copy(authToken = "lilia_rt_sse_token")
        val received = mutableListOf<RemoteSseEvent>()
        RemoteHttpClient(FakeDeviceStore())
            .streamEvents(pc, taskId = "task-9") { ev ->
                received.add(ev)
                received.size < 2
            }
            .getOrThrow()

        assertEquals("Bearer lilia_rt_sse_token", capturedAuth.get())
        assertEquals(2, received.size)
        assertEquals("connected", received[0].eventType)
        assertEquals("7", received[1].id)
        assertEquals("task.updated", received[1].eventType)
        assertTrue(received[1].data.contains("task-9"))
    }

    private fun startBridge(handler: (HttpExchange) -> Unit): HttpServer {
        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        server.createContext("/") { exchange ->
            try {
                handler(exchange)
            } catch (err: Throwable) {
                exchange.respond("""{ "ok": false, "error": "${err.message}" }""", 500)
            }
        }
        server.start()
        servers.add(server)
        return server
    }

    private fun HttpExchange.respond(body: String, statusCode: Int = 200) {
        val bytes = body.toByteArray(Charsets.UTF_8)
        responseHeaders.add("Content-Type", "application/json; charset=utf-8")
        sendResponseHeaders(statusCode, bytes.size.toLong())
        responseBody.use { it.write(bytes) }
    }

    private fun HttpExchange.respondEmpty(statusCode: Int) {
        sendResponseHeaders(statusCode, -1)
        responseBody.close()
    }

    private fun savedPc(server: HttpServer): SavedPc = SavedPc(
        endpointId = "pc-endpoint",
        displayName = "Desk",
        protocolVersion = 1,
        pairingUri = "lilia-remote://pair?v=1",
        bridgeUrl = bridgeUrl(server),
        lastActiveAt = 1710000000000,
    )

    private fun bridgeUrl(server: HttpServer): String =
        "http://127.0.0.1:${server.address.port}"

    private fun assertSessionForkCommand(command: JSONObject, sourceTurnId: String, mode: String) {
        assertEquals("session_fork", command.getString("type"))
        assertEquals(true, command.getBoolean("excludeTurns"))
        assertEquals(sourceTurnId, command.getString("sourceTurnId"))
        assertEquals(mode, command.getString("mode"))
    }

    private class FakeDeviceStore : RemoteDeviceStore {
        val seenEndpointIds = mutableListOf<String>()

        override fun deviceEndpointId(): String = "android-device-1"

        override fun savePairing(ticket: RemotePairingTicket, authToken: String): SavedPc = SavedPc(
            endpointId = ticket.endpointId,
            displayName = ticket.pcName,
            protocolVersion = ticket.protocolVersion,
            pairingUri = ticket.rawUri,
            bridgeUrl = ticket.bridgeUrl,
            lastActiveAt = 1710000000000,
            authToken = authToken,
        )

        override fun markActivePcSeen(pc: SavedPc, now: Long): SavedPc {
            seenEndpointIds.add(pc.endpointId)
            return pc.copy(lastActiveAt = now)
        }
    }
}
