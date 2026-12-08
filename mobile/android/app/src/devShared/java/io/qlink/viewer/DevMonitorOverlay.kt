package io.qlink.viewer

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.zIndex
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONObject
import kotlin.math.roundToInt

private data class DevEventRow(
    val seq: Long,
    val tsMs: Long,
    val level: String,
    val phase: String,
    val domain: String,
    val action: String,
    val outcome: String,
    val durationMs: Long,
    val tag: String,
    val dataJson: String,
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun DevMonitorOverlay(
    hubHttp: String,
    token: String,
    deviceId: String,
    nativeClient: QlinkNative,
    onToast: (String) -> Unit,
) {
    if (!BuildConfig.IS_DEV_CHANNEL) return

    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var open by remember { mutableStateOf(false) }
    var tab by remember { mutableIntStateOf(0) } // 0=实时 1=事件 2=异常
    var filter by remember { mutableStateOf("all") }
    var offsetX by remember { mutableFloatStateOf(16f) }
    var offsetY by remember { mutableFloatStateOf(220f) }

    var lastSeq by remember { mutableLongStateOf(0L) }
    var errorCount by remember { mutableIntStateOf(0) }
    var warnCount by remember { mutableIntStateOf(0) }
    var markCount by remember { mutableIntStateOf(0) }
    var latestSnap by remember { mutableStateOf<JSONObject?>(null) }
    var events by remember { mutableStateOf<List<DevEventRow>>(emptyList()) }
    var busyAction by remember { mutableStateOf<String?>(null) }
    var autoTestRunning by remember { mutableStateOf(false) }
    var autoTestStageText by remember { mutableStateOf("") }
    var autoTestPct by remember { mutableIntStateOf(0) }
    var autoTestLastRunId by remember { mutableStateOf("") }
    var stage7Enabled by remember { mutableStateOf(true) }
    var stage7FileCount by remember { mutableIntStateOf(0) }
    var stage7PcapCount by remember { mutableIntStateOf(0) }
    var stage7Bytes by remember { mutableLongStateOf(0L) }

    LaunchedEffect(open, autoTestRunning) {
        while (true) {
            runCatching {
                val atRaw = nativeClient.autoTestStatusJson()
                val atObj = JSONObject(atRaw)
                val runningNow = atObj.optBoolean("running", false)
                val pctNow = atObj.optInt("progress_pct", 0)
                val idxNow = atObj.optInt("stage_idx", 0)
                val totalNow = atObj.optInt("stage_total", 14)
                val nameNow = atObj.optString("stage_name", "")
                val runIdNow = atObj.optString("run_id", "")
                val wasRunning = autoTestRunning
                autoTestRunning = runningNow
                autoTestPct = pctNow
                autoTestStageText = if (nameNow.isNotEmpty()) "S$idxNow/$totalNow $nameNow ($pctNow%)" else ""
                if (wasRunning && !runningNow && runIdNow.isNotEmpty() && runIdNow != autoTestLastRunId) {
                    autoTestLastRunId = runIdNow
                    onToast("全功能自测完成，正在自动上传全量日志...")
                    scope.launch {
                        val res = DevTelemetry.uploadZipToHub(
                            context,
                            hubHttp,
                            token,
                            deviceId,
                            latestSnap?.optString("session_id").orEmpty(),
                            false,
                        )
                        onToast("自测完成 · ${res.getOrElse { it.message ?: "本地已落盘" }}")
                    }
                }
            }
            runCatching {
                val raw = DevTelemetry.poll(lastSeq)
                val obj = JSONObject(raw)
                errorCount = obj.optInt("error_count", errorCount)
                warnCount = obj.optInt("warn_count", warnCount)
                markCount = obj.optInt("mark_count", markCount)
                obj.optJSONObject("latest_snapshot")?.let { latestSnap = it }
                val latest = obj.optLong("latest_seq", lastSeq)
                if (latest > lastSeq) lastSeq = latest
                val arr = obj.optJSONArray("events")
                if (arr != null && arr.length() > 0) {
                    val incoming = ArrayList<DevEventRow>(arr.length())
                    for (i in 0 until arr.length()) {
                        val e = arr.optJSONObject(i) ?: continue
                        incoming.add(
                            DevEventRow(
                                seq = e.optLong("seq"),
                                tsMs = e.optLong("ts_ms"),
                                level = e.optString("level", "INFO"),
                                phase = e.optString("phase", "IDLE"),
                                domain = e.optString("domain", ""),
                                action = e.optString("action", ""),
                                outcome = e.optString("outcome", "ok"),
                                durationMs = e.optLong("duration_ms", 0L),
                                tag = e.optString("tag", ""),
                                dataJson = e.optJSONObject("data")?.toString() ?: "",
                            )
                        )
                    }
                    events = (events + incoming).takeLast(300)
                }
            }
            runCatching {
                val s7Obj = JSONObject(DevTelemetry.getStage7StatusJson())
                stage7Enabled = s7Obj.optBoolean("enabled", stage7Enabled)
                stage7FileCount = s7Obj.optInt("file_count", 0)
                stage7PcapCount = s7Obj.optInt("pcap_count", 0)
                stage7Bytes = s7Obj.optLong("total_bytes", 0L)
            }
            delay(if (open || autoTestRunning) 1000L else 2500L)
        }
    }

    val snapData = latestSnap?.optJSONObject("data")
    val liveFps = snapData?.optDouble("fps", 0.0) ?: 0.0
    val liveRtt = snapData?.optDouble("rtt_ms", 0.0) ?: 0.0

    Box(modifier = Modifier.fillMaxSize().zIndex(99f)) {
        // Draggable floating DEV pill
        Surface(
            shape = RoundedCornerShape(999.dp),
            color = Color(0xEB0F172A),
            shadowElevation = 8.dp,
            modifier = Modifier
                .offset { IntOffset(offsetX.roundToInt(), offsetY.roundToInt()) }
                .border(
                    1.dp,
                    if (errorCount > 0) Color(0xFFEF4444) else Color(0xFF38BDF8),
                    RoundedCornerShape(999.dp),
                )
                .pointerInput(Unit) {
                    detectDragGestures { change, dragAmount ->
                        change.consume()
                        offsetX = (offsetX + dragAmount.x).coerceIn(0f, 900f)
                        offsetY = (offsetY + dragAmount.y).coerceIn(60f, 2000f)
                    }
                }
                .clickable { open = true },
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(7.dp)
                        .background(if (errorCount > 0) Color(0xFFEF4444) else Color(0xFF22C55E), RoundedCornerShape(50)),
                )
                Text("DEV", color = Color(0xFF38BDF8), fontSize = 11.sp, fontWeight = FontWeight.Bold, fontFamily = FontFamily.Monospace)
                if (autoTestRunning) {
                    Text(
                        "自测 $autoTestPct%",
                        color = Color(0xFF4ADE80),
                        fontSize = 10.sp,
                        fontWeight = FontWeight.Bold,
                        fontFamily = FontFamily.Monospace,
                    )
                } else if (liveFps > 0.5) {
                    Text(
                        "${liveFps.roundToInt()}f ${liveRtt.roundToInt()}ms",
                        color = Color(0xFFE2E8F0),
                        fontSize = 10.sp,
                        fontFamily = FontFamily.Monospace,
                    )
                }
                if (errorCount > 0) {
                    Text("E$errorCount", color = Color(0xFFFCA5A5), fontSize = 10.sp, fontWeight = FontWeight.Bold)
                }
                if (stage7Enabled) {
                    Text(
                        "抓包${stage7Bytes / 1024}K",
                        color = Color(0xFF86EFAC),
                        fontSize = 9.sp,
                        fontFamily = FontFamily.Monospace,
                    )
                }
            }
        }
    }

    if (open) {
        ModalBottomSheet(
            onDismissRequest = { open = false },
            containerColor = Color(0xFF0B1120),
            contentColor = Color(0xFFE2E8F0),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .fillMaxHeight(0.84f)
                    .padding(horizontal = 14.dp, vertical = 6.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                // Header
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("Qlink Dev 诊断台", color = Color(0xFF38BDF8), fontWeight = FontWeight.Bold, fontSize = 15.sp)
                    Text(
                        "E:$errorCount  W:$warnCount  M:$markCount",
                        color = Color(0xFF94A3B8),
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                    )
                }

                // Action toolbar (manual upload + 1-click full AutoTest)
                Row(
                    modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    DevActionChip(
                        if (autoTestRunning) "停止自测 ($autoTestPct%)" else "一键全功能自测",
                        if (autoTestRunning) Color(0xFFDC2626) else Color(0xFF16A34A),
                        busyAction == null,
                    ) {
                        if (autoTestRunning) {
                            nativeClient.stopAutoTest()
                            onToast("正在安全停止自测并恢复默认画质...")
                        } else {
                            val rc = nativeClient.startAutoTest()
                            when (rc) {
                                0 -> {
                                    autoTestRunning = true
                                    onToast("已启动 v3.0 极限高压混沌自测（35M原画/20次狂切/120Hz输入/64MiB双向文件/20s全通道满载）")
                                }
                                -1 -> onToast("请先连接一台电脑后再启动全功能自测")
                                else -> onToast("自测已在运行中")
                            }
                        }
                    }
                    DevActionChip("打点异常", Color(0xFFD97706), busyAction == null) {
                        DevTelemetry.markAnomaly("android_manual_mark")
                        markCount += 1
                        onToast("已打点异常书签 (-60s/+15s)")
                    }
                    DevActionChip(
                        if (stage7Enabled) "暂停抓包(${stage7Bytes / 1024}K)" else "开启抓包",
                        if (stage7Enabled) Color(0xFF0F766E) else Color(0xFF475569),
                        busyAction == null,
                    ) {
                        val next = !stage7Enabled
                        DevTelemetry.setStage7Capture(next, false)
                        stage7Enabled = next
                        onToast(if (next) "已开启手机端全链路抓包(.pcapng + 8段QPC + ClockSync)" else "已暂停抓包并落盘缓冲")
                    }
                    DevActionChip("清抓包", Color(0xFF475569), busyAction == null) {
                        val n = DevTelemetry.clearStage7Capture()
                        stage7FileCount = 0
                        stage7PcapCount = 0
                        stage7Bytes = 0L
                        onToast("已清空 $n 个旧抓包文件，可直接开始新一轮手机控电脑实测")
                    }
                    DevActionChip(if (busyAction == "slice") "上传中..." else "上传切片", Color(0xFF0284C7), busyAction == null) {
                        busyAction = "slice"
                        scope.launch {
                            val res = DevTelemetry.uploadZipToHub(context, hubHttp, token, deviceId, latestSnap?.optString("session_id").orEmpty(), true)
                            busyAction = null
                            onToast(res.getOrElse { it.message ?: "上传失败" })
                        }
                    }
                    DevActionChip(if (busyAction == "full") "上传中..." else "上传全量", Color(0xFF1E293B), busyAction == null) {
                        busyAction = "full"
                        scope.launch {
                            val res = DevTelemetry.uploadZipToHub(context, hubHttp, token, deviceId, latestSnap?.optString("session_id").orEmpty(), false)
                            busyAction = null
                            onToast(res.getOrElse { it.message ?: "上传失败" })
                        }
                    }
                    DevActionChip("本地分享ZIP", Color(0xFF1E293B), busyAction == null) {
                        busyAction = "zip"
                        scope.launch {
                            val res = DevTelemetry.shareZipFile(context, false)
                            busyAction = null
                            res.onFailure { onToast(it.message ?: "导出失败") }
                        }
                    }
                    DevActionChip("清空", Color(0xFF334155), busyAction == null) {
                        DevTelemetry.clear()
                        events = emptyList()
                        errorCount = 0
                        warnCount = 0
                        markCount = 0
                    }
                }

                if (autoTestStageText.isNotEmpty()) {
                    Text(
                        text = if (autoTestRunning) "▶ 正在自测：$autoTestStageText（全程自动写全量日志，完成后自动上传）" else "✓ 上次自测：$autoTestStageText",
                        color = if (autoTestRunning) Color(0xFF4ADE80) else Color(0xFF94A3B8),
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                    )
                }

                // Tabs
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf("实时状态", "事件流 (${events.size})", "异常摘要").forEachIndexed { idx, label ->
                        Surface(
                            shape = RoundedCornerShape(8.dp),
                            color = if (tab == idx) Color(0xFF0284C7) else Color(0xFF1E293B),
                            modifier = Modifier.clickable { tab = idx },
                        ) {
                            Text(label, color = Color.White, fontSize = 12.sp, modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp))
                        }
                    }
                }

                when (tab) {
                    0 -> {
                        if (snapData == null) {
                            Text("当前未建立远控连接（空载期所有按钮/API/网络事件仍在持续落盘记录）。", color = Color(0xFF94A3B8), fontSize = 12.sp)
                        } else {
                            val metrics = listOf(
                                "RTT / 端到端" to "${String.format("%.1f", snapData.optDouble("rtt_ms"))} ms / ${String.format("%.1f", snapData.optDouble("frame_delay_ms"))} ms",
                                "五段延迟(采/编/网/解/显)" to "${String.format("%.1f", snapData.optDouble("cap_p50_ms"))}/${String.format("%.1f", snapData.optDouble("enc_p50_ms"))}/${String.format("%.1f", snapData.optDouble("net_fec_p50_ms"))}/${String.format("%.1f", snapData.optDouble("dec_p50_ms"))}/${String.format("%.1f", snapData.optDouble("present_p50_ms"))} ms",
                                "FPS / 码率" to "${String.format("%.1f", snapData.optDouble("fps"))} fps / ${String.format("%.0f", snapData.optDouble("kbps"))} kbps",
                                "丢包 / FEC不可恢复" to "${String.format("%.2f", snapData.optDouble("loss_pct"))}% / ${String.format("%.2f", snapData.optDouble("fec_unrec_pct"))}%",
                                "本地丢帧 / FEC恢复" to "${snapData.optLong("local_drop_frames")} / ${snapData.optLong("fec_recovered")}",
                                "路由 / PathEpoch" to "${snapData.optString("route", "-")} (ep=${snapData.optLong("path_epoch")})",
                                "编解码 / 采集" to "${snapData.optString("codec", "-")} · ${snapData.optString("encoder_name", "-")} · ${snapData.optString("capture_mode", "-")}",
                                "分辨率 / BPP" to "${snapData.optInt("active_width")}x${snapData.optInt("active_height")} · bpp=${String.format("%.3f", snapData.optDouble("bpp"))}",
                                "QUIC CWND / 拥塞 / MTU" to "${snapData.optLong("cwnd_bytes") / 1024} KB / ${snapData.optLong("congestion_events")} / ${snapData.optInt("mtu")}",
                                "双端 IP / 热状态" to "${snapData.optString("host_ip", "-")} ↔ ${snapData.optString("client_ip", "-")} · T=${snapData.optInt("thermal_level")}",
                            )
                            LazyColumn(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                items(metrics) { (k, v) ->
                                    Row(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .background(Color(0xFF111827), RoundedCornerShape(8.dp))
                                            .padding(horizontal = 10.dp, vertical = 8.dp),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                    ) {
                                        Text(k, color = Color(0xFF94A3B8), fontSize = 11.sp)
                                        Text(v, color = Color(0xFFF8FAFC), fontSize = 11.sp, fontFamily = FontFamily.Monospace)
                                    }
                                }
                            }
                        }
                    }

                    1 -> {
                        Row(
                            modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            listOf("all" to "全部", "err" to "错误", "ui" to "UI", "api" to "API", "conn" to "连接", "mark" to "打点").forEach { (k, label) ->
                                Surface(
                                    shape = RoundedCornerShape(6.dp),
                                    color = if (filter == k) Color(0xFF334155) else Color(0xFF111827),
                                    modifier = Modifier.clickable { filter = k },
                                ) {
                                    Text(label, color = Color(0xFFE2E8F0), fontSize = 11.sp, modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp))
                                }
                            }
                        }
                        val filtered = events.asReversed().filter { e ->
                            when (filter) {
                                "err" -> e.level == "ERROR" || e.level == "WARN" || e.outcome == "err"
                                "ui" -> e.domain.startsWith("ui.")
                                "api" -> e.domain.startsWith("http.")
                                "conn" -> e.domain.startsWith("conn.") || e.domain.startsWith("ffi.") || e.domain.startsWith("net.")
                                "mark" -> e.tag == "USER_MARK"
                                else -> true
                            }
                        }
                        LazyColumn(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            items(filtered, key = { it.seq }) { e ->
                                val lvlColor = when (e.level) {
                                    "ERROR" -> Color(0xFFF87171)
                                    "WARN" -> Color(0xFFFBBF24)
                                    else -> Color(0xFF38BDF8)
                                }
                                Column(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .background(Color(0xFF111827), RoundedCornerShape(6.dp))
                                        .padding(8.dp),
                                ) {
                                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                                        Text(e.level, color = lvlColor, fontSize = 10.sp, fontWeight = FontWeight.Bold, fontFamily = FontFamily.Monospace)
                                        Text("${e.domain}/${e.action}", color = Color(0xFFF8FAFC), fontSize = 11.sp, fontFamily = FontFamily.Monospace)
                                        if (e.durationMs > 0) {
                                            Text("${e.durationMs}ms", color = Color(0xFF94A3B8), fontSize = 10.sp, fontFamily = FontFamily.Monospace)
                                        }
                                        if (e.tag.isNotEmpty()) {
                                            Text("[${e.tag}]", color = Color(0xFFF59E0B), fontSize = 10.sp, fontWeight = FontWeight.Bold)
                                        }
                                    }
                                    if (e.dataJson.isNotEmpty()) {
                                        Text(e.dataJson.take(220), color = Color(0xFF94A3B8), fontSize = 10.sp, fontFamily = FontFamily.Monospace)
                                    }
                                }
                            }
                        }
                    }

                    else -> {
                        val anomalies = events.asReversed().filter { it.tag.isNotEmpty() || it.level == "ERROR" || it.level == "WARN" }
                        if (anomalies.isEmpty()) {
                            Text("暂未检测到异常事件或根因标签。", color = Color(0xFF94A3B8), fontSize = 12.sp)
                        } else {
                            LazyColumn(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                items(anomalies.take(60), key = { it.seq }) { e ->
                                    Column(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .background(Color(0xFF1F1622), RoundedCornerShape(6.dp))
                                            .padding(8.dp),
                                    ) {
                                        Text(
                                            "[${e.tag.ifEmpty { e.level }}] ${e.domain}/${e.action}",
                                            color = Color(0xFFFCA5A5),
                                            fontSize = 11.sp,
                                            fontWeight = FontWeight.SemiBold,
                                            fontFamily = FontFamily.Monospace,
                                        )
                                        if (e.dataJson.isNotEmpty()) {
                                            Text(e.dataJson.take(220), color = Color(0xFFCBD5E1), fontSize = 10.sp, fontFamily = FontFamily.Monospace)
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun DevActionChip(label: String, bg: Color, enabled: Boolean, onClick: () -> Unit) {
    Surface(
        shape = RoundedCornerShape(8.dp),
        color = if (enabled) bg else bg.copy(alpha = 0.5f),
        modifier = Modifier.clickable(enabled = enabled, onClick = onClick),
    ) {
        Text(label, color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.Medium, modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp))
    }
}
