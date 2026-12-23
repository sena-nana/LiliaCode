package com.lilia.remote

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

/** Lists PCs found on the local network next to the one step each of them still needs. */
@Composable
internal fun NearbyPcs(
    discoveredPcs: List<DiscoveredPc>,
    savedPcs: List<SavedPc>,
    pairingUri: String,
    busy: Boolean,
    onConnect: (SavedPc, DiscoveredPc) -> Unit,
    onUseAddress: (String) -> Unit,
) {
    if (discoveredPcs.isEmpty()) return
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(
            "附近的电脑",
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.onBackground,
        )
        discoveredPcs.forEach { discovered ->
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    discovered.name,
                    modifier = Modifier.weight(1f),
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onBackground,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                when (val action = nearbyPcAction(discovered, savedPcs, pairingUri)) {
                    is NearbyPcAction.Connect -> NearbyPcButton("连接", busy) {
                        onConnect(action.pc, discovered)
                    }
                    is NearbyPcAction.UseAddress -> NearbyPcButton("填入地址", busy) {
                        onUseAddress(action.pairingUri)
                    }
                    NearbyPcAction.Ready -> NearbyPcHint("可以配对")
                    NearbyPcAction.NeedsCode -> NearbyPcHint("扫描电脑上的二维码")
                }
            }
        }
    }
}

@Composable
private fun NearbyPcButton(label: String, busy: Boolean, onClick: () -> Unit) {
    OutlinedButton(onClick = onClick, enabled = !busy, shape = RoundedCornerShape(8.dp)) {
        Text(label)
    }
}

@Composable
private fun NearbyPcHint(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
}
