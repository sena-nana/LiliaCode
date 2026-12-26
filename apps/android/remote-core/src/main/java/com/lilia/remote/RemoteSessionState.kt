package com.lilia.remote

const val UNTRUSTED_PC_MESSAGE = "这台电脑已取消信任本手机，请重新配对。"

const val UNCONFIRMED_SEND_CODE = "unconfirmed"
const val UNCONFIRMED_SEND_MESSAGE = "还没有收到电脑的确认，消息仍保留在输入框中。"

private const val TASK_DEPENDENCY_CYCLE_MESSAGE = "检测到任务依赖循环，无法启动会话。"

/** What the user writes to a task. It stays until the PC has the message. */
data class RemoteDraft(
    val text: String = "",
    val sent: RemoteSentMessage? = null,
) {
    /** The same message keeps its name when it is sent again. */
    fun send(anchor: RemoteBranchAnchor?): RemoteDraft {
        val message = text.trim()
        if (sent != null && sent.text == message && sent.anchor == anchor) return this
        return copy(sent = RemoteSentMessage(message, anchor, newRemoteTurnId()))
    }

    fun taken(turnId: String): RemoteDraft = when {
        sent?.turnId != turnId -> this
        text.trim() == sent.text -> RemoteDraft()
        else -> RemoteDraft(text)
    }

    fun seenIn(timeline: List<RemoteTimelineItem>): RemoteDraft =
        if (sent != null && timeline.any { it.isMessageOf(sent.turnId) }) taken(sent.turnId) else this
}

data class RemoteSentMessage(
    val text: String,
    val anchor: RemoteBranchAnchor?,
    val turnId: String,
)

fun RemoteTimelineItem.isMessageOf(turnId: String): Boolean = role == "user" && messageId == turnId

fun isUnconfirmedSend(err: Throwable?): Boolean =
    (err as? RemoteBridgeException)?.code == UNCONFIRMED_SEND_CODE

/** The message [turnId] arrived although its reply was lost, if its [draft] was already cleared. */
fun Result<Unit>.orSeen(draft: RemoteDraft, turnId: String): Result<Unit> =
    if (isUnconfirmedSend(exceptionOrNull()) && draft.sent?.turnId != turnId) Result.success(Unit) else this

/** One draft as strings, to be kept while the app is restarted. */
fun RemoteDraft.toSaved(): List<String> =
    listOf(text) + sent?.let {
        listOf(it.text, it.turnId, it.anchor?.mode?.name.orEmpty(), it.anchor?.sourceTurnId.orEmpty())
    }.orEmpty()

fun remoteDraftFromSaved(saved: List<String>): RemoteDraft {
    val sent = saved.drop(1).takeIf { it.size == 4 }?.let { (text, turnId, mode, sourceTurnId) ->
        val anchor = mode.takeIf { it.isNotEmpty() }
            ?.let { RemoteBranchAnchor(sourceTurnId, RemoteSessionForkMode.valueOf(it)) }
        RemoteSentMessage(text, anchor, turnId)
    }
    return RemoteDraft(saved.first(), sent)
}

data class ActivePcSwitcherItem(
    val pc: SavedPc,
    val active: Boolean,
)

fun savedPcConnectionMatches(current: SavedPc?, candidate: SavedPc): Boolean =
    current != null && activePcConnectionMatches(current, candidate)

fun shouldIgnorePcResult(current: SavedPc?, candidate: SavedPc): Boolean =
    current == null || !savedPcConnectionMatches(current, candidate)

fun shouldClearActivePcForFailure(err: Throwable): Boolean =
    err is RemoteBridgeException && (err.code == "unauthorized" || err.code == "forbidden")

fun activePcSwitcherItems(
    activePc: SavedPc?,
    savedPcs: List<SavedPc>,
): List<ActivePcSwitcherItem> {
    val pcs = buildList {
        activePc?.let { add(it) }
        savedPcs.forEach { pc ->
            if (none { activePcConnectionMatches(it, pc) }) {
                add(pc)
            }
        }
    }
    return pcs.map { pc ->
        ActivePcSwitcherItem(
            pc = pc,
            active = activePc != null && activePcConnectionMatches(activePc, pc),
        )
    }
}

fun RemoteTaskDetail.withRelatedTasks(tasks: List<RemoteTaskSummary>): RemoteTaskDetail {
    val byId = LinkedHashMap<String, RemoteTaskSummary>()
    tasks.forEach { byId[it.taskId] = it }
    byId[task.taskId] = task
    return copy(relatedTasks = byId.values.toList())
}

fun RemoteTaskDetail.withOlderTimelinePage(page: RemoteTimelinePage): RemoteTaskDetail {
    val mergedTimeline = RemotePayloadParser.prependTimeline(timeline, page.events)
    val mergedPage = timelinePage.copy(
        events = mergedTimeline,
        beforeCursor = page.beforeCursor,
        hasMoreBefore = page.hasMoreBefore,
    )
    return copy(timeline = mergedTimeline, timelinePage = mergedPage)
}

fun syncInboxTaskStatus(
    tasks: List<RemoteTaskSummary>,
    detail: RemoteTaskDetail,
): List<RemoteTaskSummary> =
    tasks.map { task ->
        if (task.taskId == detail.task.taskId) {
            task.copy(
                status = detail.task.status,
                pendingAction = detail.pendingInteraction?.title,
            )
        } else {
            task
        }
    }

data class TaskRunBlockInfo(
    val reason: String,
    val chain: List<RemoteTaskSummary>,
)

fun taskRunBlockInfo(
    task: RemoteTaskSummary,
    tasks: List<RemoteTaskSummary>,
): TaskRunBlockInfo? {
    val byId = LinkedHashMap<String, RemoteTaskSummary>()
    tasks.forEach { byId[it.taskId] = it }
    byId[task.taskId] = task
    val dependencyBlock = dependencyRunBlockInfo(task, byId, listOf(task), LinkedHashSet())
    if (task.status == "blocked") {
        return TaskRunBlockInfo(
            reason = "此任务已标记为阻塞，无法启动会话。",
            chain = dependencyBlock?.chain ?: listOf(task),
        )
    }
    return dependencyBlock
}

private fun dependencyRunBlockInfo(
    task: RemoteTaskSummary,
    byId: Map<String, RemoteTaskSummary>,
    chain: List<RemoteTaskSummary>,
    visiting: MutableSet<String>,
): TaskRunBlockInfo? {
    if (!visiting.add(task.taskId)) {
        return TaskRunBlockInfo(
            reason = TASK_DEPENDENCY_CYCLE_MESSAGE,
            chain = chain,
        )
    }
    for (dependencyId in task.dependsOn) {
        val dependency = byId[dependencyId] ?: continue
        val nextChain = chain + dependency
        if (visiting.contains(dependency.taskId)) {
            return TaskRunBlockInfo(
                reason = TASK_DEPENDENCY_CYCLE_MESSAGE,
                chain = nextChain,
            )
        }
        if (dependency.status != "done") {
            return TaskRunBlockInfo(
                reason = "依赖任务完成前无法发送：${dependency.title}（${taskStatusLabel(dependency.status)}）。",
                chain = nextChain,
            )
        }
        dependencyRunBlockInfo(dependency, byId, nextChain, visiting)?.let {
            return it
        }
    }
    visiting.remove(task.taskId)
    return null
}

fun taskStatusLabel(status: String): String =
    when (status) {
        "draft" -> "草稿"
        "waiting" -> "等待中"
        "running" -> "运行中"
        "blocked" -> "阻塞"
        "done" -> "已完成"
        "cancelled" -> "已取消"
        else -> status.ifBlank { "等待中" }
    }

data class InteractionOptionQuestion(
    val questionId: String,
    val mode: String,
    val minSelections: Int,
    val maxSelections: Int?,
    val options: List<InteractionOption>,
)

data class InteractionOption(
    val id: String,
    val label: String,
    val description: String?,
)

fun interactionOptionQuestion(interaction: PendingInteraction): InteractionOptionQuestion? {
    if (interaction.kind != "ask_user" && interaction.kind != "plan_approval") return null
    val question = interaction.raw
        .optJSONObject("payload")
        ?.optJSONArray("questions")
        ?.optJSONObject(0)
        ?: return null
    val options = question.optJSONArray("options") ?: return null
    if (options.length() == 0) return null
    val mode = question.optString("mode").ifBlank { "single" }
    if (mode != "single" && mode != "multi") return null
    val parsed = buildList {
        for (index in 0 until options.length()) {
            val option = options.optJSONObject(index) ?: continue
            val label = option.optString("label")
                .ifBlank { option.optString("id") }
                .ifBlank { "选项 ${index + 1}" }
            val id = option.optString("id")
                .ifBlank { label }
            add(
                InteractionOption(
                    id = id,
                    label = label,
                    description = option.optString("description").takeIf { it.isNotBlank() },
                ),
            )
        }
        if (question.optBoolean("allowOther")) {
            add(InteractionOption(id = "other", label = "其他", description = null))
        }
    }
    if (parsed.isEmpty()) return null
    val questionId = question.optString("id").ifBlank { "question-0" }
    val minSelections = if (mode == "multi") {
        question.optInt("minSelections", 1).coerceAtLeast(0)
    } else {
        1
    }
    val maxSelections = if (mode == "multi" && question.has("maxSelections")) {
        question.optInt("maxSelections", parsed.size).coerceAtLeast(minSelections)
    } else {
        null
    }
    return InteractionOptionQuestion(
        questionId = questionId,
        mode = mode,
        minSelections = minSelections,
        maxSelections = maxSelections,
        options = parsed,
    )
}

fun selectedOptionsByQuestion(
    question: InteractionOptionQuestion?,
    selectedOptions: Set<String>,
): Map<String, List<String>> {
    if (question == null || selectedOptions.isEmpty()) return emptyMap()
    val ordered = question.options
        .map { it.id }
        .filter { selectedOptions.contains(it) }
    if (ordered.isEmpty()) return emptyMap()
    return mapOf(question.questionId to ordered)
}

fun interactionCanSubmit(
    question: InteractionOptionQuestion?,
    selectedOptions: Set<String>,
    responseText: String,
): Boolean {
    if (question == null) return true
    if (selectedOptions.size < question.minSelections) return false
    if (question.maxSelections != null && selectedOptions.size > question.maxSelections) return false
    if (selectedOptions.contains("other") && responseText.trim().isEmpty()) return false
    return true
}

fun taskInboxUnsupportedMessage(): String =
    "当前电脑桥接端不支持任务收件箱。"
