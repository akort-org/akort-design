use super::*;

#[derive(Debug)]
pub struct WireMessageSplicer<'a> {
    budget: &'a RequestMemoryBudget,
    reservation: MemoryReservation,
    header_buf: Vec<u8>,
    nodes_buf: Vec<u8>,
    node_count: u32,
    blobs_buf: Vec<u8>,
    blob_count: u32,
}

impl<'a> WireMessageSplicer<'a> {
    pub fn new(budget: &'a RequestMemoryBudget) -> DesignResult<Self> {
        Ok(Self {
            budget,
            reservation: budget.try_reserve(0)?,
            header_buf: Vec::new(),
            nodes_buf: Vec::new(),
            node_count: 0,
            blobs_buf: Vec::new(),
            blob_count: 0,
        })
    }
    pub fn push_header_field_raw(&mut self, raw: &[u8]) -> DesignResult<()> {
        reserve_buf(
            &mut self.header_buf,
            raw.len(),
            self.budget,
            &mut self.reservation,
        )?;
        self.header_buf.extend_from_slice(raw);
        Ok(())
    }
    pub fn push_node_change_raw(&mut self, raw: &[u8]) -> DesignResult<()> {
        let next = self
            .node_count
            .checked_add(1)
            .ok_or_else(|| codec("nodeChanges overflow"))?;
        reserve_buf(
            &mut self.nodes_buf,
            raw.len(),
            self.budget,
            &mut self.reservation,
        )?;
        self.nodes_buf.extend_from_slice(raw);
        self.node_count = next;
        Ok(())
    }
    pub fn push_node_change_value(
        &mut self,
        schema: &KiwiSchema,
        value: &KiwiValue,
    ) -> DesignResult<()> {
        self.push_node_change_raw(&encode_message(schema, "NodeChange", value)?)
    }
    pub fn push_node_change_strict(
        &mut self,
        schema: &KiwiSchema,
        value: &KiwiValue,
    ) -> DesignResult<()> {
        self.push_node_change_raw(&encode_message_strict(schema, "NodeChange", value)?)
    }
    pub fn push_blob_entry_raw(&mut self, raw: &[u8]) -> DesignResult<()> {
        let next = self
            .blob_count
            .checked_add(1)
            .ok_or_else(|| codec("blobs overflow"))?;
        reserve_buf(
            &mut self.blobs_buf,
            raw.len(),
            self.budget,
            &mut self.reservation,
        )?;
        self.blobs_buf.extend_from_slice(raw);
        self.blob_count = next;
        Ok(())
    }
    pub fn push_blob_payload(&mut self, schema: &KiwiSchema, payload: &[u8]) -> DesignResult<u32> {
        let idx = self.blob_count;
        let next = idx.checked_add(1).ok_or_else(|| codec("blobs overflow"))?;
        let plen = u32::try_from(payload.len()).map_err(|_| codec("blob payload > u32::MAX"))?;
        let def = schema.definition("Blob")?;
        let mut hdr = ByteWriter::with_capacity(10);
        let has_term = match def.kind {
            KiwiDefKind::Struct => {
                let ok = def.fields.len() == 1
                    && def.fields[0].name == "bytes"
                    && def.fields[0].is_array
                    && matches!(def.fields[0].field_type, Some(KiwiFieldType::Byte));
                if !ok {
                    return Err(codec("unsupported `Blob` struct layout"));
                }
                hdr.write_var_uint(plen);
                false
            }
            KiwiDefKind::Message => {
                let bf = schema
                    .field_of("Blob", "bytes")
                    .ok_or_else(|| codec("`Blob` missing `bytes`"))?;
                hdr.write_var_uint(bf.value);
                hdr.write_var_uint(plen);
                true
            }
            KiwiDefKind::Enum => return Err(codec("`Blob` cannot be an enum")),
        };
        let entry_len = hdr
            .len()
            .checked_add(payload.len())
            .and_then(|n| n.checked_add(usize::from(has_term)))
            .ok_or_else(|| {
                limit_err(
                    "MAX_PEAK_REQUEST_BYTES",
                    u64::MAX,
                    self.budget.limit_bytes() as u64,
                )
            })?;
        reserve_buf(
            &mut self.blobs_buf,
            entry_len,
            self.budget,
            &mut self.reservation,
        )?;
        self.blobs_buf.extend_from_slice(hdr.as_slice());
        self.blobs_buf.extend_from_slice(payload);
        if has_term {
            self.blobs_buf.push(0);
        }
        self.blob_count = next;
        Ok(idx)
    }
    pub fn node_count(&self) -> u32 {
        self.node_count
    }
    pub fn blob_count(&self) -> u32 {
        self.blob_count
    }

    pub fn finish_message_bytes(
        self,
        schema: &KiwiSchema,
        limits: &DesignLimits,
    ) -> DesignResult<(Vec<u8>, MemoryReservation)> {
        if self.node_count as usize > limits.max_node_changes {
            return Err(limit_err(
                "MAX_NODE_CHANGES",
                u64::from(self.node_count),
                limits.max_node_changes as u64,
            ));
        }
        let mk_hdr = |name: &str, count: u32| -> DesignResult<ByteWriter> {
            let mut w = ByteWriter::with_capacity(10);
            if count > 0 {
                let f = schema
                    .field_of("Message", name)
                    .ok_or_else(|| codec(format!("missing `{name}`")))?;
                w.write_var_uint(f.value);
                w.write_var_uint(count);
            }
            Ok(w)
        };
        let (nc_hdr, blobs_hdr) = (
            mk_hdr("nodeChanges", self.node_count)?,
            mk_hdr("blobs", self.blob_count)?,
        );
        let total = [
            self.header_buf.len(),
            nc_hdr.len(),
            self.nodes_buf.len(),
            blobs_hdr.len(),
            self.blobs_buf.len(),
            1,
        ]
        .into_iter()
        .try_fold(0_usize, usize::checked_add)
        .ok_or_else(|| {
            limit_err(
                "MAX_KIWI_DECOMPRESSED_BYTES",
                u64::MAX,
                limits.max_kiwi_decompressed_bytes as u64,
            )
        })?;
        if total > limits.max_kiwi_decompressed_bytes {
            return Err(limit_err(
                "MAX_KIWI_DECOMPRESSED_BYTES",
                total as u64,
                limits.max_kiwi_decompressed_bytes as u64,
            ));
        }
        let budget = self.budget;
        let mut out_res = budget.try_reserve(total)?;
        let mut w = ByteWriter::new();
        w.reserve_exact(total);
        if w.capacity() > total {
            reserve_additional(budget, &mut out_res, w.capacity() - total)?;
        }
        w.write_raw_bytes(&self.header_buf);
        if self.node_count > 0 {
            w.write_raw_bytes(nc_hdr.as_slice());
            w.write_raw_bytes(&self.nodes_buf);
        }
        if self.blob_count > 0 {
            w.write_raw_bytes(blobs_hdr.as_slice());
            w.write_raw_bytes(&self.blobs_buf);
        }
        w.write_var_uint(0);
        drop((
            self.header_buf,
            self.nodes_buf,
            self.blobs_buf,
            self.reservation,
        ));
        let mut out = w.into_vec();
        finalize_budgeted_vec(&mut out, 0, budget, &mut out_res)?;
        Ok((out, out_res))
    }

    pub fn finish_compact_store(
        self,
        schema: &KiwiSchema,
        limits: &DesignLimits,
    ) -> DesignResult<(CompactWireStore, MemoryReservation)> {
        let budget = self.budget;
        let (msg, msg_res) = self.finish_message_bytes(schema, limits)?;
        let built = build_compact_wire_store(schema, &msg, budget, limits);
        drop((msg, msg_res));
        built
    }
}
