package com.omniaudio.app.ui

import android.view.LayoutInflater
import android.view.ViewGroup
import androidx.core.content.ContextCompat
import androidx.recyclerview.widget.RecyclerView
import com.omniaudio.app.R
import com.omniaudio.app.databinding.ItemPlaylistChipBinding
import uniffi.omniaudio_core.PlaylistSummary

class PlaylistChipsAdapter(
    private val onSelect: (PlaylistSummary) -> Unit,
) : RecyclerView.Adapter<PlaylistChipsAdapter.Holder>() {
    private var items: List<PlaylistSummary> = emptyList()
    private var selectedId: String? = null

    fun submit(newItems: List<PlaylistSummary>, activeId: String?) {
        items = newItems
        selectedId = activeId
        notifyDataSetChanged()
    }

    override fun onCreateViewHolder(parent: ViewGroup, viewType: Int): Holder {
        val binding = ItemPlaylistChipBinding.inflate(
            LayoutInflater.from(parent.context),
            parent,
            false
        )
        return Holder(binding)
    }

    override fun onBindViewHolder(holder: Holder, position: Int) {
        val item = items[position]
        val isSelected = item.id == selectedId
        val ctx = holder.binding.root.context

        holder.binding.chipName.text = item.name
        holder.binding.chipCount.text = "${item.trackCount} bài"
        holder.binding.chipRoot.setBackgroundResource(
            if (isSelected) R.drawable.bg_btn_primary else R.drawable.bg_btn_secondary
        )
        holder.binding.chipName.setTextColor(
            ContextCompat.getColor(ctx, R.color.text_primary)
        )
        holder.binding.chipCount.setTextColor(
            if (isSelected) 0xFFE2E8F0.toInt()
            else ContextCompat.getColor(ctx, R.color.text_secondary)
        )
        holder.binding.chipRoot.setOnClickListener { onSelect(item) }
    }

    override fun getItemCount(): Int = items.size

    class Holder(val binding: ItemPlaylistChipBinding) : RecyclerView.ViewHolder(binding.root)
}
