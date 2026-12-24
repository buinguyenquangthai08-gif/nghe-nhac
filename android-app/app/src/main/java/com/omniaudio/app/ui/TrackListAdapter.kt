package com.omniaudio.app.ui

import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import androidx.core.content.ContextCompat
import androidx.recyclerview.widget.RecyclerView
import com.omniaudio.app.R
import com.omniaudio.app.databinding.ItemTrackBinding
import uniffi.omniaudio_core.Track

class TrackListAdapter(
    private val editable: Boolean,
    private val onClickTrack: (index: Int, track: Track) -> Unit,
    private val onMoveUp: ((index: Int) -> Unit)? = null,
    private val onMoveDown: ((index: Int) -> Unit)? = null,
    private val onDelete: ((index: Int, track: Track) -> Unit)? = null,
) : RecyclerView.Adapter<TrackListAdapter.Holder>() {
    private var items: List<Track> = emptyList()
    private var activeTrackId: String? = null

    fun submit(newItems: List<Track>, playingTrackId: String?) {
        items = newItems
        activeTrackId = playingTrackId
        notifyDataSetChanged()
    }

    override fun onCreateViewHolder(parent: ViewGroup, viewType: Int): Holder {
        val binding = ItemTrackBinding.inflate(
            LayoutInflater.from(parent.context),
            parent,
            false
        )
        return Holder(binding)
    }

    override fun onBindViewHolder(holder: Holder, position: Int) {
        val track = items[position]
        val ctx = holder.binding.root.context
        val isActive = track.id == activeTrackId

        FormatUtils.bindPlatformBadge(holder.binding.tvBadge, track.sourcePlatform)
        holder.binding.tvTitle.text = track.title
        holder.binding.tvTitle.setTextColor(
            ContextCompat.getColor(ctx, if (isActive) R.color.accent_primary else R.color.text_primary)
        )
        holder.binding.tvPreviewTag.visibility = if (track.isPreview) View.VISIBLE else View.GONE

        val durationLabel = FormatUtils.formatDurationMs(track.durationMs)
        holder.binding.tvMeta.text = "${track.artist} · $durationLabel"

        holder.binding.trackRowRoot.setOnClickListener {
            val adapterPos = holder.bindingAdapterPosition
            if (adapterPos != RecyclerView.NO_POSITION) {
                onClickTrack(adapterPos, track)
            }
        }

        if (editable) {
            holder.binding.actionButtons.visibility = View.VISIBLE
            holder.binding.btnMoveUp.alpha = if (position > 0) 1f else 0.3f
            holder.binding.btnMoveDown.alpha = if (position < items.lastIndex) 1f else 0.3f

            holder.binding.btnMoveUp.setOnClickListener {
                val pos = holder.bindingAdapterPosition
                if (pos > 0) onMoveUp?.invoke(pos)
            }
            holder.binding.btnMoveDown.setOnClickListener {
                val pos = holder.bindingAdapterPosition
                if (pos != RecyclerView.NO_POSITION && pos < items.lastIndex) onMoveDown?.invoke(pos)
            }
            holder.binding.btnDeleteTrack.setOnClickListener {
                val pos = holder.bindingAdapterPosition
                if (pos != RecyclerView.NO_POSITION) onDelete?.invoke(pos, track)
            }
        } else {
            holder.binding.actionButtons.visibility = View.GONE
        }
    }

    override fun getItemCount(): Int = items.size

    class Holder(val binding: ItemTrackBinding) : RecyclerView.ViewHolder(binding.root)
}
