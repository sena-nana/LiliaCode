package com.lilia.remote

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** The tests of the PC bridge read the same file, so both sides agree on requests and answers. */
class RemoteInteractionContractTest {
    private val cases = JSONArray(
        javaClass.getResource("/interactions.json")!!.readText(),
    ).objects()

    @Test
    fun readsQuestionsAndPlansFromThePc() {
        for (case in cases) {
            val name = case.getString("name")
            val interaction = pendingInteraction(case)
            val payload = case.getJSONObject("pending").getJSONObject("payload")

            assertEquals(name, payload.getString("title"), interaction.title)
            assertEquals(name, case.getString("body"), interaction.body)
            assertEquals(
                name,
                case.optJSONArray("options")?.toList(),
                interactionOptionQuestion(interaction)?.options?.map { it.id },
            )
        }
    }

    @Test
    fun answersTheWayThePcReadsThem() {
        for (case in cases) {
            val interaction = pendingInteraction(case)
            for (action in case.getJSONArray("actions").objects()) {
                val selected = action.getJSONArray("selected").map { it.toString() }.toSet()
                val result = RemoteInteractionAdapter.resultForInteraction(
                    interaction,
                    action.getBoolean("approve"),
                    action.getString("text"),
                    selectedOptionsByQuestion(interactionOptionQuestion(interaction), selected),
                )

                assertTrue(
                    "${case.getString("name")}: $result",
                    action.getJSONObject("result").similar(result),
                )
            }
        }
    }

    private fun pendingInteraction(case: JSONObject): PendingInteraction =
        RemotePayloadParser.parseTaskDetail(
            taskId = "conversation-1",
            taskPayload = JSONObject("""{ "task": { "id": "conversation-1" } }"""),
            timelinePayload = JSONObject("""{ "events": [] }"""),
            pendingPayload = JSONObject().put(
                "interactions",
                JSONArray().put(case.getJSONObject("pending")),
            ),
        ).pendingInteraction!!

    private fun JSONArray.objects(): List<JSONObject> = List(length()) { getJSONObject(it) }
}
