use super::*;

impl GatewayRuntime {
    pub(super) fn activate(
        &self,
        hello: TerminalWebClientControl,
    ) -> Result<ActiveAttachment, ConnectionError> {
        let TerminalWebClientControl::Hello {
            session_id,
            attachment_id,
            size,
            cwd,
            inherit_session_id,
            ..
        } = hello
        else {
            return Err(ConnectionError::HelloRequired);
        };
        size.validate()
            .map_err(|message| ConnectionError::InvalidMessage(message.into()))?;
        if !(1..=MAX_TERMINAL_SESSION_ID).contains(&session_id) {
            return Err(ConnectionError::InvalidSessionId(session_id));
        }
        if inherit_session_id.is_some_and(|inherited| {
            !(1..=MAX_TERMINAL_SESSION_ID).contains(&inherited) || inherited == session_id
        }) {
            return Err(ConnectionError::InheritedSessionUnavailable(
                inherit_session_id.unwrap_or_default(),
            ));
        }
        let _session_operation = self.session_operation(session_id)?;
        let connection_id = Uuid::new_v4();
        let retained = if let Some(attachment_id) = attachment_id {
            let attachments = lock(&self.attachments)?;
            attachments.get(&attachment_id).map(|attachment| {
                (
                    attachment_id,
                    attachment.session_id,
                    attachment.terminal_id,
                    attachment.client_id,
                    attachment.next_input_sequence,
                    attachment.resize_generation,
                    attachment.metadata_revision,
                    attachment.active_connection,
                )
            })
        } else {
            None
        };
        if let Some((
            attachment_id,
            retained_session_id,
            terminal_id,
            client_id,
            next_input_sequence,
            resize_generation,
            metadata_revision,
            active_connection,
        )) = retained
        {
            if retained_session_id != session_id {
                return Err(ConnectionError::AttachmentSessionMismatch);
            }
            if active_connection.is_some() {
                return Err(ConnectionError::AttachmentBusy);
            }
            let (lease_id, _) = self.daemon.acquire_input_lease(terminal_id, client_id)?;
            let next_resize_generation = resize_generation + 1;
            if let Err(error) =
                self.daemon
                    .resize_terminal(terminal_id, next_resize_generation, size)
            {
                let _ = self
                    .daemon
                    .release_input_lease(terminal_id, lease_id, client_id);
                return Err(error.into());
            }
            {
                let mut attachments = lock(&self.attachments)?;
                let attachment = attachments
                    .get_mut(&attachment_id)
                    .ok_or(ConnectionError::AttachmentState)?;
                if attachment.session_id != session_id
                    || attachment.terminal_id != terminal_id
                    || attachment.active_connection.is_some()
                {
                    let _ = self
                        .daemon
                        .release_input_lease(terminal_id, lease_id, client_id);
                    return Err(ConnectionError::AttachmentState);
                }
                attachment.resize_generation = next_resize_generation;
                attachment.active_connection = Some(connection_id);
            }
            return Ok(ActiveAttachment {
                session_id,
                attachment_id,
                connection_id,
                terminal_id,
                client_id,
                lease_id,
                next_input_sequence,
                resize_generation: next_resize_generation,
                metadata_revision,
            });
        }

        let inherited_cwd = if let Some(inherited_session_id) = inherit_session_id {
            let inherited_terminal_id = {
                let attachments = lock(&self.attachments)?;
                attachments
                    .values()
                    .find(|attachment| attachment.session_id == inherited_session_id)
                    .map(|attachment| attachment.terminal_id)
                    .ok_or(ConnectionError::InheritedSessionUnavailable(
                        inherited_session_id,
                    ))?
            };
            self.daemon
                .terminal_working_directory(inherited_terminal_id)?
        } else {
            None
        };
        let attachment_id = TerminalAttachmentId::new();
        let terminal_id = self.daemon.open_user_shell(
            inherited_cwd.or(cwd).or_else(|| self.default_cwd.clone()),
            size,
        )?;
        let client_id = ClientId::new();
        let (lease_id, _) = match self.daemon.acquire_input_lease(terminal_id, client_id) {
            Ok(lease) => lease,
            Err(error) => {
                let _ = self.daemon.close_and_forget_terminal(terminal_id);
                return Err(error.into());
            }
        };
        let attachment = Attachment {
            session_id,
            terminal_id,
            client_id,
            next_input_sequence: 1,
            resize_generation: 0,
            active_connection: Some(connection_id),
            metadata_revision: 0,
            title: None,
            cwd: None,
        };
        lock(&self.attachments)?.insert(attachment_id, attachment.clone());
        Ok(ActiveAttachment {
            session_id,
            attachment_id,
            connection_id,
            terminal_id,
            client_id,
            lease_id,
            next_input_sequence: attachment.next_input_sequence,
            resize_generation: attachment.resize_generation,
            metadata_revision: attachment.metadata_revision,
        })
    }

    pub(super) fn accept_metadata(
        &self,
        active: &ActiveAttachment,
        revision: u64,
        title: Option<String>,
        cwd: Option<String>,
    ) -> Result<(), ConnectionError> {
        if revision == 0
            || !valid_display_metadata(title.as_deref(), MAX_TERMINAL_TITLE_BYTES, false)
            || !valid_display_metadata(cwd.as_deref(), MAX_TERMINAL_CWD_BYTES, true)
        {
            return Err(ConnectionError::InvalidMetadata);
        }
        let mut attachments = lock(&self.attachments)?;
        let attachment = connected_attachment(&mut attachments, active)?;
        if revision <= attachment.metadata_revision {
            return Ok(());
        }
        attachment.metadata_revision = revision;
        attachment.title = title;
        attachment.cwd = cwd;
        Ok(())
    }

    pub(super) fn accept_input(
        &self,
        active: &ActiveAttachment,
        sequence: u64,
        bytes: Vec<u8>,
    ) -> Result<(), ConnectionError> {
        let _session_operation = self.session_operation(active.session_id)?;
        {
            let mut attachments = lock(&self.attachments)?;
            let attachment = connected_attachment(&mut attachments, active)?;
            if sequence != attachment.next_input_sequence {
                return Err(ConnectionError::InputSequence {
                    expected: attachment.next_input_sequence,
                    actual: sequence,
                });
            }
        }
        self.daemon.write_terminal_input(
            active.client_id,
            TerminalInputFrame {
                terminal_id: active.terminal_id,
                lease_id: active.lease_id,
                sequence,
                bytes,
            },
        )?;
        let mut attachments = lock(&self.attachments)?;
        let attachment = connected_attachment(&mut attachments, active)?;
        if sequence != attachment.next_input_sequence {
            return Err(ConnectionError::InputSequence {
                expected: attachment.next_input_sequence,
                actual: sequence,
            });
        }
        attachment.next_input_sequence += 1;
        Ok(())
    }

    pub(super) fn accept_resize(
        &self,
        active: &ActiveAttachment,
        generation: u64,
        size: TerminalSize,
    ) -> Result<(), ConnectionError> {
        let _session_operation = self.session_operation(active.session_id)?;
        {
            let mut attachments = lock(&self.attachments)?;
            let attachment = connected_attachment(&mut attachments, active)?;
            let expected = attachment.resize_generation + 1;
            if generation != expected {
                return Err(ConnectionError::ResizeGeneration {
                    expected,
                    actual: generation,
                });
            }
        }
        self.daemon
            .resize_terminal(active.terminal_id, generation, size)?;
        let mut attachments = lock(&self.attachments)?;
        let attachment = connected_attachment(&mut attachments, active)?;
        let expected = attachment.resize_generation + 1;
        if generation != expected {
            return Err(ConnectionError::ResizeGeneration {
                expected,
                actual: generation,
            });
        }
        attachment.resize_generation = generation;
        Ok(())
    }

    pub(super) fn close_attachment(
        &self,
        active: &ActiveAttachment,
    ) -> Result<(), ConnectionError> {
        let _session_operation = self.session_operation(active.session_id)?;
        {
            let mut attachments = lock(&self.attachments)?;
            connected_attachment(&mut attachments, active)?;
        }
        self.daemon
            .close_and_forget_terminal(active.terminal_id)
            .map_err(ConnectionError::Daemon)?;
        lock(&self.attachments)?.remove(&active.attachment_id);
        Ok(())
    }

    pub(super) fn close_session(&self, session_id: u16) -> Result<(), ConnectionError> {
        let _session_operation = self.session_operation(session_id)?;
        let (attachment_id, terminal_id) = {
            let attachments = lock(&self.attachments)?;
            let Some((attachment_id, terminal_id)) = attachments
                .iter()
                .find(|(_, attachment)| attachment.session_id == session_id)
                .map(|(attachment_id, attachment)| (*attachment_id, attachment.terminal_id))
            else {
                return Ok(());
            };
            (attachment_id, terminal_id)
        };
        self.daemon
            .close_and_forget_terminal(terminal_id)
            .map_err(ConnectionError::Daemon)?;
        lock(&self.attachments)?.remove(&attachment_id);
        Ok(())
    }

    pub(super) fn deactivate(&self, active: &ActiveAttachment) {
        let Ok(_session_operation) = self.session_operation(active.session_id) else {
            return;
        };
        let _ =
            self.daemon
                .release_input_lease(active.terminal_id, active.lease_id, active.client_id);
        if let Ok(mut attachments) = self.attachments.lock()
            && let Some(attachment) = attachments.get_mut(&active.attachment_id)
            && attachment.active_connection == Some(active.connection_id)
        {
            attachment.active_connection = None;
        }
    }

    fn session_operation(&self, session_id: u16) -> Result<MutexGuard<'_, ()>, ConnectionError> {
        lock(&self.session_operations[usize::from(session_id)])
    }
}

fn connected_attachment<'a>(
    attachments: &'a mut HashMap<TerminalAttachmentId, Attachment>,
    active: &ActiveAttachment,
) -> Result<&'a mut Attachment, ConnectionError> {
    let attachment = attachments
        .get_mut(&active.attachment_id)
        .ok_or(ConnectionError::AttachmentState)?;
    if attachment.active_connection != Some(active.connection_id)
        || attachment.terminal_id != active.terminal_id
        || attachment.client_id != active.client_id
    {
        return Err(ConnectionError::AttachmentState);
    }
    Ok(attachment)
}
