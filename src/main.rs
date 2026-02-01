use crdt::*;
use futures::channel::mpsc;
use futures::{FutureExt, StreamExt, select};
use matchbox_socket::{ChannelConfig, PeerId, PeerState, RtcIceServerConfig, WebRtcSocket};
use rand::distr::{Alphanumeric, SampleString};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::iter::zip;

/// Defines the payload types exchanged between peers over the network.
///
/// This enum encapsulates all possible actions that can modify the document state
/// or transmit information between clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
enum NetworkMessage {
    Crdt(CrdtOp),
    Sync(SyncMsg),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum SyncMsg {
    AskForState,
    SendState(Vec<u8>),
}

// Cast from SyncMsg message to NetworkMessage
impl From<SyncMsg> for NetworkMessage {
    fn from(msg: SyncMsg) -> Self {
        NetworkMessage::Sync(msg)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum CrdtOp {
    // CRDT operations
    Insert(Item),
    InsertMultiple(Vec<Item>),
    Delete(Id),
    DeleteMultiple(Vec<Id>),
}

// Cast from CrdtOp message to NetworkMessage
impl From<CrdtOp> for NetworkMessage {
    fn from(msg: CrdtOp) -> Self {
        NetworkMessage::Crdt(msg)
    }
}

impl fmt::Display for NetworkMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetworkMessage::Crdt(op) => write!(f, "{}", op),
            NetworkMessage::Sync(msg) => write!(f, "{}", msg),
        }
    }
}

impl fmt::Display for SyncMsg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncMsg::AskForState => {
                write!(f, "AskForState")
            }
            SyncMsg::SendState(data) => {
                // On affiche la taille du blob, pas le contenu binaire !
                write!(f, "FullSync ({} bytes)", data.len())
            }
        }
    }
}

impl fmt::Display for CrdtOp {
    /// Formats the message for logging purposes.
    ///
    /// Instead of printing the full content of vectors (which could be huge),
    /// it displays a summary (e.g., "InsertMultiple (50 items)").
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CrdtOp::Insert(_) => {
                write!(f, " Insert (1 item)")
            }
            CrdtOp::InsertMultiple(items) => {
                write!(f, " InsertMultiple ({} items)", items.len())
            }
            CrdtOp::Delete(_) => {
                write!(f, " Delete (1 ID)")
            }
            CrdtOp::DeleteMultiple(ids) => {
                write!(f, " DeleteMultiple ({} IDs)", ids.len())
            }
        }
    }
}

/// Processes a network message and attempts to apply it to the local document.
///
/// This function acts as the **Controller** logic:
/// 1. It attempts to execute the operation on the CRDT (`doc`).
/// 2. If dependencies are missing (out-of-order delivery), it buffers the message.
/// 3. If successful, it updates the UI selection indices to keep the cursor stable.
/// 4. It recursively retries pending messages that might have been unblocked by this operation.
///
/// # Arguments
///
/// * `selection_start` - Mutable reference to the user's cursor start.
/// * `selection_end` - Mutable reference to the user's cursor end.
/// * `link_id_to_pending_messages` - The causal buffer. Maps a missing ID to a list of messages waiting for it.
/// * `msg` - The payload received from the network.
/// * `doc` - The CRDT document instance.
///
/// # Returns
///
/// Returns `true` if the document was modified (triggering a UI redraw), `false` otherwise.
fn handle_instructions<T>(
    selection_start: &mut usize,
    selection_end: &mut usize,
    link_id_to_pending_messages: &mut HashMap<Id, Vec<CrdtOp>>,
    msg: CrdtOp,
    doc: &mut T,
) -> bool
where
    T: Document,
{
    match msg {
        CrdtOp::Insert(item) => {
            match doc.insert_instruction(item.clone()) {
                // Insert succeed
                InsertInstructionResult::InsertAt(insert_index) => {
                    if insert_index <= *selection_start {
                        *selection_start += 1;
                    }
                    if insert_index <= *selection_end {
                        *selection_end += 1;
                    }

                    // Some messages might have need this item to be inserted before occuring, so we handle them
                    // We might optimize this, when a delete message is pending, by directly inserting the item with delete = true
                    if let Some(items) = link_id_to_pending_messages.remove(&item.id) {
                        items.into_iter().for_each(|pending_message| {
                            let _ = handle_instructions(
                                selection_start,
                                selection_end,
                                link_id_to_pending_messages,
                                pending_message,
                                doc,
                            );
                        });
                    }
                    return true;
                }

                //Insert error, we put the message in pending message
                InsertInstructionResult::OriginLeftNotFound(id)
                | InsertInstructionResult::OriginRightNotFound(id) => {
                    link_id_to_pending_messages
                        .entry(id)
                        .or_default()
                        .push(CrdtOp::Insert(item));
                    return false;
                }
            }
        }

        CrdtOp::InsertMultiple(items) => {
            // We clone the whole vector 'items'. This is the expensive part (memory-wise)
            // but necessary to keep the original data in case of failure.
            // Might be optimizable by changing the InsertResult struct.
            match doc.insert_multiple_instruction(items.clone()) {
                InsertInstructionResult::InsertAt(insert_index) => {
                    if insert_index <= *selection_start {
                        *selection_start += items.len();
                    }

                    if insert_index <= *selection_end {
                        *selection_end += items.len();
                    }

                    for item in &items {
                        if let Some(pending_messages) = link_id_to_pending_messages.remove(&item.id)
                        {
                            pending_messages.into_iter().for_each(|pending_message| {
                                let _ = handle_instructions(
                                    selection_start,
                                    selection_end,
                                    link_id_to_pending_messages,
                                    pending_message,
                                    doc,
                                );
                            });
                        }
                    }
                    return true;
                }

                //Insert error, we put the message in pending message
                InsertInstructionResult::OriginRightNotFound(id)
                | InsertInstructionResult::OriginLeftNotFound(id) => {
                    link_id_to_pending_messages
                        .entry(id)
                        .or_default()
                        .push(CrdtOp::InsertMultiple(items));
                    return false;
                }
            }
        }

        CrdtOp::Delete(id) => match doc.delete_instruction(id.clone()) {
            DeleteInstructionResult::DeletedAt(delete_index) => {
                if delete_index < *selection_start && *selection_start > 0 {
                    *selection_start -= 1;
                }
                if delete_index < *selection_end && *selection_end > 0 {
                    *selection_end -= 1;
                }
                return true;
            }

            DeleteInstructionResult::NotFound => {
                // If not found, we wait for the corresponding insert instruction
                link_id_to_pending_messages
                    .entry(id.clone())
                    .or_default()
                    .push(CrdtOp::Delete(id));
                return false;
            }

            DeleteInstructionResult::AlreadyDeleted => return false,
        },

        CrdtOp::DeleteMultiple(ids) => {
            let mut change = false;

            let delete_result = doc.delete_multiple_instruction(ids.clone());
            for (result, id) in zip(delete_result, ids) {
                match result {
                    DeleteInstructionResult::DeletedAt(delete_index) => {
                        if delete_index < *selection_start && *selection_start > 0 {
                            *selection_start -= 1;
                        }
                        if delete_index < *selection_end && *selection_end > 0 {
                            *selection_end -= 1;
                        }
                        change = true;
                    }

                    DeleteInstructionResult::NotFound => {
                        // We can't do a DeleteMultiple message, because the message must be assigned to the corresponding missing id,
                        // Here, we only have delete.
                        link_id_to_pending_messages
                            .entry(id.clone())
                            .or_default()
                            .push(CrdtOp::Delete(id));
                    }

                    DeleteInstructionResult::AlreadyDeleted => {}
                }
            }
            return change;
        }
    }
}

use wasm_bindgen_futures::spawn_local;
use web_sys::{DragEvent, HtmlTextAreaElement, InputEvent, KeyboardEvent, MouseEvent};
use yew::prelude::*;

/// Represents an atomic edit operation derived from user input.
///
/// Since the browser's `InputEvent` only gives the final state of the text,
/// we must decompose the change into atomic CRDT-compatible actions:
/// * Insertions (Single or Batch)
/// * Deletions (Single or Batch)
#[derive(Debug, Clone)]
enum UserAction {
    /// Insertion of a single character at a specific visual index.
    /// Arguments: (char, index)
    InsertChar(char, usize),

    /// Insertion of a multiple characters at a specific visual index. (e.g. paste)
    /// Arguments: (chars, index)
    InsertChars(Vec<char>, usize),

    /// Deletion of a range of characters.
    /// Arguments: (index, number of deleted characters)
    Delete(usize, usize),
}

/// The state manager responsible for diffing text changes.
///
/// It maintains a shadow copy of the content (`content`) and the cursor state
/// to guess the user's intent when an input event occurs.
struct InputHandler {
    /// Shadow copy of the text content used for diffing.
    content: Vec<char>,
    /// Last known cursor/selection start position.
    last_sel_start: usize,
    /// Last known cursor/selection end position.
    /// Usually, if `last_sel_start != last_sel_end`, and the users input,
    /// he expects to delete the selection.
    last_sel_end: usize,
}

impl InputHandler {
    /// Analyzes the new text state and returns a list of atomic `UserAction`s.
    ///
    /// This function uses a heuristic strategy for common patterns.
    ///
    /// # Returns
    /// A tuple containing:
    /// * `Vec<UserAction>`: The resolved atomic actions.
    /// * `&'static str`: A debug label indicating which path was taken.
    fn handle_input(&mut self, new_chars: Vec<char>) -> (Vec<UserAction>, &'static str) {
        let old_chars = &self.content;
        let old_len = old_chars.len();
        let new_len = new_chars.len();

        // See if the user has selected something before doing an action
        let sel_len = if self.last_sel_end > self.last_sel_start {
            self.last_sel_end - self.last_sel_start
        } else {
            0
        };

        // Case 1 : Insertion of 1 character without selection
        if sel_len == 0 && new_len == old_len + 1 {
            let start_idx = self.find_first_diff_index(old_chars, &new_chars);
            if start_idx < new_len {
                let inserted_char = new_chars[start_idx];
                self.content = new_chars;
                return (
                    vec![UserAction::InsertChar(inserted_char, start_idx)],
                    "Fast Path 1 (Insert)",
                );
            }
        }

        // Case 2 : Deletion of 1 character without selection
        if sel_len == 0 && old_len > 0 && new_len == old_len - 1 {
            let start_idx = self.find_first_diff_index(&new_chars, old_chars);
            if start_idx < old_len {
                self.content = new_chars;
                return (
                    vec![UserAction::Delete(start_idx, 1)],
                    "Fast Path 2 (Delete)",
                );
            }
        }

        // Case 3 : Replacement of a selection and Paste

        let old_change_end = if sel_len > 0 {
            self.last_sel_end
        } else {
            self.last_sel_start
        };
        let start_idx = self.last_sel_start;

        if old_change_end > old_len {
            gloo_console::warn!(format!(
                "Correction of  cursor : {} > real one {}",
                old_change_end, old_len
            ));
        }

        let suffix_len = old_len - old_change_end;

        // If there's an insertion or a deletion
        if new_len >= start_idx + suffix_len {
            let new_suffix_start = new_len - suffix_len;

            let old_suffix = &old_chars[old_change_end..];
            let new_suffix = &new_chars[new_suffix_start..];

            // If it is an expected case, where the suffix remains the same
            if old_suffix == new_suffix {
                let mut actions = Vec::new();

                if sel_len > 0 {
                    actions.push(UserAction::Delete(start_idx, sel_len));
                }

                if new_suffix_start > start_idx {
                    let inserted_slice = &new_chars[start_idx..new_suffix_start];

                    if inserted_slice.len() == 1 {
                        actions.push(UserAction::InsertChar(inserted_slice[0], start_idx));
                    } else {
                        actions.push(UserAction::InsertChars(inserted_slice.to_vec(), start_idx));
                    }
                }

                self.content = new_chars;
                return (actions, "Fast Path 3 (Paste)");
            }
        }

        // All unexpected cases (unicode replacement for instance)
        // Use of a costly function to evaluate the actions
        self.fallback_slow_path(new_chars, sel_len)
    }

    /// Robust diff algorithm based on Prefix/Suffix analysis.
    ///
    /// Identifies the longest shared prefix and longest shared suffix between old and new content.
    /// Everything in between is treated as a modification (Deletions + Insertions).
    ///
    //// # Returns
    /// A tuple containing:
    /// * `Vec<UserAction>`: The sequence of atomic actions (Delete/Insert) required to transform `old_chars` into `new_chars`.
    /// * `&'static str`: A debug label ("Slow Path ...") to identify that this fallback algorithm was used.
    fn fallback_slow_path(
        &mut self,
        new_chars: Vec<char>,
        sel_len: usize,
    ) -> (Vec<UserAction>, &'static str) {
        let mut actions = Vec::new();
        //We need the ownership of the old_chars to be able to simulate the operations
        let mut old_chars = std::mem::take(&mut self.content);

        //The old len without the selected content, because we will delete it
        let mut old_len = old_chars.len();

        if sel_len > 0 {
            actions.push(UserAction::Delete(self.last_sel_start, sel_len));
            // We delete of the selection
            if self.last_sel_start + sel_len <= old_chars.len() {
                old_chars.drain(self.last_sel_start..(self.last_sel_start + sel_len));
                old_len -= sel_len;
            }
        }

        let new_len = new_chars.len();

        // Shared prefix
        let mut prefix = 0;
        while prefix < old_len && prefix < new_len && old_chars[prefix] == new_chars[prefix] {
            prefix += 1;
        }

        // Shared suffix
        let mut suffix = 0;
        let max_suffix = (old_len - prefix).min(new_len - prefix);
        while suffix < max_suffix {
            if old_chars[old_len - 1 - suffix] != new_chars[new_len - 1 - suffix] {
                break;
            }
            suffix += 1;
        }

        // Differences
        // All characters that are in the old string but not in the new string must be removed
        let deletion_length = old_len - prefix - suffix;
        if deletion_length > 0 {
            actions.push(UserAction::Delete(prefix, deletion_length));
        }

        // All characters that are in the new string but not in the old string must be added
        let insertion_length = new_len - prefix - suffix;
        if insertion_length > 0 {
            let slice = &new_chars[prefix..(new_len - suffix)];
            if insertion_length == 1 {
                actions.push(UserAction::InsertChar(slice[0], prefix));
            } else {
                actions.push(UserAction::InsertChars(slice.to_vec(), prefix));
            }
        }

        self.content = new_chars;
        return (actions, "Slow Path (Prefix/Suffix)");
    }

    /// Light function to compute the first index where a difference occures between 2 vectors.
    /// Assume that only 1 characters differs, else use other compute
    fn find_first_diff_index(&self, short_vec: &[char], long_vec: &[char]) -> usize {
        for (i, c) in short_vec.iter().enumerate() {
            if *c != long_vec[i] {
                return i;
            }
        }
        short_vec.len()
    }
}

/// Represents the events that drive the application state changes
enum AppMsg {
    /// Received a raw text update from the HTML textarea (User typing) and the position of the cursor.
    /// Contains the *full* new content of the textarea for diffing.
    /// Might be optimizable by only giving a local slice based on the view
    LocalInput(String, usize),
    /// Messages from network to modify the CRDT and the text
    CrdtNetworkInput(CrdtOp),
    /// Messages for newcomers, PeerId is to know to who we should reply
    SyncNetworkInput(SyncMsg, PeerId),
    /// Use to update the selection (cursor)
    UpdateSelection(usize, usize),
}

// Cast from network message to app msg
impl From<(NetworkMessage, PeerId)> for AppMsg {
    fn from((net_msg, peer_id): (NetworkMessage, PeerId)) -> Self {
        match net_msg {
            NetworkMessage::Crdt(op) => AppMsg::CrdtNetworkInput(op),
            NetworkMessage::Sync(sync) => AppMsg::SyncNetworkInput(sync, peer_id),
        }
    }
}

/// The main state container for the Yew Component.
struct App<T: Document> {
    /// The CRDT model, which contains the text
    doc: T,
    /// The visual representation of the document string to render the `<textarea>`.
    text_content: String,
    /// Helper to convert raw DOM inputs into atomic CRDT actions (Diffing logic).
    input_handler: InputHandler,
    /// counter incremented for every local operation to ensure ID uniqueness.
    op_counter: usize,
    /// Unique identifier for this client.
    agent_name: String,
    /// Channel to send generated operations *out* to the network (WebSocket).
    /// Option PeerId is the receiver (None for broadcast)
    /// Wrapped in `Option` because the connection might not be established immediately.
    net_tx: Option<mpsc::UnboundedSender<(NetworkMessage, Option<PeerId>)>>,
    /// Stores messages that arrived out-of-order (e.g., an insertion referencing a parent we haven't received yet).
    link_id_to_pending_messages: HashMap<Id, Vec<CrdtOp>>,
    /// Direct reference to the HTML `<textarea>` element.
    textarea_ref: NodeRef,
}

impl<T: Document + 'static> Component for App<T> {
    type Message = AppMsg;

    type Properties = ();

    fn create(ctx: &Context<Self>) -> Self {
        // We generate a random agent name to ensure unique ID generation in the CRDT.
        // (However, we do not provide verification of replicates)
        let agent_name = Alphanumeric.sample_string(&mut rand::rng(), 8);
        let doc = T::create_new_doc(agent_name.clone());

        let (to_net_tx, mut from_yew_rx) = mpsc::unbounded::<(NetworkMessage, Option<PeerId>)>();

        let link = ctx.link().clone();

        //create a thread to communicate with the network
        spawn_local(async move {
            let window = web_sys::window().unwrap();
            let protocol = window.location().protocol().unwrap();
            let host = window.location().host().unwrap();

            let ws_protocol = if protocol == "https:" { "wss" } else { "ws" };

            let room_url = format!("{}://{}/room_demo", ws_protocol, host);

            // Having a reliable channel ensure that no messages are lost and all messages from one agent arrives in order
            // (but conflict still exists between multiple agents)
            let (mut socket, loop_fut) = WebRtcSocket::builder(room_url)
                .add_channel(ChannelConfig::reliable())
                .ice_server(RtcIceServerConfig {
                    urls: vec!["stun:stun.l.google.com:19302".to_string()],
                    ..Default::default()
                })
                .build();
            let mut channel = socket.take_channel(0).unwrap();
            let config_bincode = bincode::config::standard();

            // Thread for matchbox info
            let loop_fut = loop_fut.fuse();
            spawn_local(async move {
                if let Err(e) = loop_fut.await {
                    gloo_console::error!(format!("Matchbox socket error : {:?}", e));
                }
            });

            // Hashset to know who are the connected peers
            let mut my_peers = HashSet::new();
            loop {
                //Distant Communication
                select! {
                    // A. Receiving (Internet -> Yew)
                    // We received a remote instruction from the network
                    packet = channel.next().fuse() => {
                        if let Some((peer_id, data)) = packet {

                            if let Ok((msg, _)) = bincode::serde::decode_from_slice::<NetworkMessage, _>(&data, config_bincode) {
                                gloo_console::log!(format!("Received \"{}\" from {:?}", msg, peer_id));
                                // We call the update to manage the operation locally
                                link.send_message((msg,peer_id));
                            }
                        }
                    },

                    // B. Sending (Yew -> Internet)
                    // We received a local operation from the user
                    local_msg = from_yew_rx.next().fuse() => {
                        if let Some((msg,target)) = local_msg {
                            let encoded_message_result = bincode::serde::encode_to_vec(&msg, config_bincode);

                            if let Ok(encoded) = encoded_message_result{
                                match target{
                                    Some(peer_id) => {
                                        gloo_console::log!(format!(" Trying to send message {} to {}", &msg,peer_id));
                                        if my_peers.contains(&peer_id){
                                            channel.send(encoded.into_boxed_slice(), peer_id);
                                        }
                                        else{
                                            gloo_console::log!(format!(" Failed to deliver a message: Peer {} is no longer alive",peer_id))
                                        }
                                    }
                                    None =>{
                                        gloo_console::log!(format!(" Trying to broadcast operation {}", &msg));
                                        gloo_console::log!(format!(" Number of receivers: {}", my_peers.len()));
                                        for peer in &my_peers {
                                            channel.send(encoded.clone().into_boxed_slice(), *peer);
                                        }
                                    }
                                }
                            }
                            else{
                                gloo_console::warn!(format!("ERROR:  Message not send : {:?}", encoded_message_result.err()));
                            }
                        }
                    }
                // C. Peer management (connection / disconnection)
                    update = socket.next().fuse() => {
                        match update {
                            Some((peer_id, state)) => {
                                match state {
                                    PeerState::Connected => {
                                        my_peers.insert(peer_id);

                                        let msg = NetworkMessage::Sync(SyncMsg::AskForState);
                                        let encoded = bincode::serde::encode_to_vec(&msg,config_bincode).unwrap();

                                        channel.send(encoded.into_boxed_slice(),peer_id);

                                        gloo_console::log!(format!(" New peer connected. ID: {:?}", peer_id));
                                    },
                                    PeerState::Disconnected => {
                                        my_peers.remove(&peer_id);
                                        gloo_console::log!(format!(" Peer disconnected. ID: {:?}", peer_id));
                                    },
                                }
                            },
                            None => {
                                gloo_console::error!(" Disconnection from matchbox server. ");
                                break;
                            }
                        }
                    }
                }
            }
        });

        Self {
            doc,
            text_content: String::new(),
            input_handler: InputHandler {
                content: Vec::new(),
                last_sel_start: 0,
                last_sel_end: 0,
            },
            net_tx: Some(to_net_tx),
            agent_name,
            op_counter: 0,

            link_id_to_pending_messages: HashMap::new(),
            textarea_ref: NodeRef::default(),
        }
    }

    /// The application update loop
    /// Handles messages (local input, network events, selection changes) and updates the state.
    ///
    /// # Returns
    /// `true` if the component needs to re-render (e.g., text changed), `false` otherwise.
    fn update(&mut self, _ctx: &Context<Self>, msg: Self::Message) -> bool {
        use CrdtOp::*;
        match msg {
            // User typed something
            AppMsg::LocalInput(new_text, cursor_position) => {
                let new_chars: Vec<char> = new_text.chars().collect();

                // Diff the new text against the old copy to find atomic actions
                let (actions, _log) = self.input_handler.handle_input(new_chars);

                for action in actions {
                    match action {
                        UserAction::InsertChar(c, idx) => {
                            let id = Id::Common {
                                agent: self.agent_name.clone(),
                                counter: self.op_counter,
                            };
                            self.op_counter += 1;

                            let item = self.doc.insert(idx, c, id);
                            let msg = Insert(item).into();
                            if let Some(tx) = &mut self.net_tx {
                                let _ = tx.unbounded_send((msg, None));
                            }
                        }
                        UserAction::InsertChars(chars, idx) => {
                            let (items, new_counter) = self.doc.insert_multiple(
                                idx,
                                chars,
                                self.op_counter,
                                &self.agent_name,
                            );
                            self.op_counter = new_counter;
                            let msg = InsertMultiple(items).into();
                            if let Some(tx) = &mut self.net_tx {
                                let _ = tx.unbounded_send((msg, None));
                            };
                        }
                        UserAction::Delete(idx, count) => {
                            if count == 1 {
                                if let Some(deleted_id) = self.doc.delete(idx) {
                                    let msg = Delete(deleted_id).into();
                                    if let Some(tx) = &mut self.net_tx {
                                        let _ = tx.unbounded_send((msg, None));
                                    }
                                }
                            } else {
                                let deleted_ids = self.doc.delete_multiple(idx, count);
                                if !deleted_ids.is_empty() {
                                    let msg = DeleteMultiple(deleted_ids).into();
                                    if let Some(tx) = &mut self.net_tx {
                                        let _ = tx.unbounded_send((msg, None));
                                    }
                                }
                            }
                        }
                    }
                }

                // Update the view model
                self.text_content = self.doc.get_string_content();

                self.input_handler.last_sel_start = cursor_position;
                self.input_handler.last_sel_end = cursor_position;
                true // Re-render
            }

            // Message received from the network
            AppMsg::CrdtNetworkInput(msg_content) => {
                // We update the selection , so the user can still write at the same place
                // even if data are inserted before
                let mut selection_start = self.input_handler.last_sel_start;
                let mut selection_end = self.input_handler.last_sel_end;
                let change = handle_instructions(
                    &mut selection_start,
                    &mut selection_end,
                    &mut self.link_id_to_pending_messages,
                    msg_content,
                    &mut self.doc,
                );

                if change {
                    self.text_content = self.doc.get_string_content();
                    self.input_handler.content = self.text_content.chars().collect();

                    self.input_handler.last_sel_start = selection_start;
                    self.input_handler.last_sel_end = selection_end;
                    return true;
                }
                false
            }

            AppMsg::SyncNetworkInput(msg_content, peer_id) => {
                match msg_content {
                    SyncMsg::AskForState => {
                        if let Some(tx) = &mut self.net_tx {
                            let items_contained = self.doc.get_all_items();
                            let _ = tx.unbounded_send((
                                SyncMsg::SendState(items_contained).into(),
                                Some(peer_id),
                            ));
                        }
                        return false;
                    }
                    SyncMsg::SendState(items_bytes) => {
                        let config_bincode = bincode::config::standard();
                        let decoded_items = bincode::serde::decode_from_slice::<Vec<Item>, _>(
                            &items_bytes,
                            config_bincode,
                        );

                        let mut change = false;
                        let mut selection_start = self.input_handler.last_sel_start;
                        let mut selection_end = self.input_handler.last_sel_end;

                        if let Ok((received_items, _)) = decoded_items {
                            let local_items = self.doc.get_all_items_references();

                            if received_items.is_empty() {
                                //If we did not receive any data, no need to do something
                                return false;
                            } else if local_items.is_empty() {
                                // Our tree is empty, and we need to fill with the items we received.
                                self.doc.insert_initial_content(received_items);
                                change = true;
                            } else {
                                // We already have data and we receive new datas from agents we met for the first time
                                // We synchronize with it
                                let local_status: HashMap<&Id, bool> = local_items
                                    .iter()
                                    .map(|item| (&item.id, item.deleted))
                                    .collect();

                                let mut items_to_add = Vec::new();
                                let mut ids_to_delete = Vec::new();

                                for received_item in received_items {
                                    match local_status.get(&received_item.id) {
                                        None => {
                                            items_to_add.push(received_item);
                                        }
                                        Some(is_deleted) => {
                                            if !is_deleted && received_item.deleted {
                                                // An delete item is fresher than a not deleted item
                                                ids_to_delete.push(received_item.id);
                                            }
                                        }
                                    }
                                }

                                for item in items_to_add {
                                    let item_changed = handle_instructions(
                                        &mut selection_start,
                                        &mut selection_end,
                                        &mut self.link_id_to_pending_messages,
                                        CrdtOp::Insert(item),
                                        &mut self.doc,
                                    );
                                    change |= item_changed;
                                }

                                if !ids_to_delete.is_empty() {
                                    change |= handle_instructions(
                                        &mut selection_start,
                                        &mut selection_end,
                                        &mut self.link_id_to_pending_messages,
                                        CrdtOp::DeleteMultiple(ids_to_delete),
                                        &mut self.doc,
                                    );
                                }
                            }
                        }

                        if change {
                            self.text_content = self.doc.get_string_content();
                            self.input_handler.content = self.text_content.chars().collect();
                            self.input_handler.last_sel_start = selection_start;
                            self.input_handler.last_sel_end = selection_end;
                            return true;
                        }

                        return false;
                    }
                }
            }

            // The cursor moved, or the user selected a new area
            AppMsg::UpdateSelection(start, end) => {
                self.input_handler.last_sel_start = start;
                self.input_handler.last_sel_end = end;
                false
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        // Callback on input
        let oninput = ctx.link().callback(|e: InputEvent| {
            let input: HtmlTextAreaElement = e.target_unchecked_into();
            let value = input.value();

            let pos = input.selection_start().unwrap_or(Some(0)).unwrap_or(0) as usize;
            AppMsg::LocalInput(value, pos)
        });

        // Callback on changing selection
        let onselect = ctx.link().callback(|e: Event| {
            let input: HtmlTextAreaElement = e.target_unchecked_into();
            let s = input.selection_start().unwrap_or(Some(0)).unwrap_or(0) as usize;
            let e = input.selection_end().unwrap_or(Some(0)).unwrap_or(0) as usize;
            AppMsg::UpdateSelection(s, e)
        });

        // keyboard and mouse callback to update the selection
        let onmouseup = {
            let onselect = onselect.clone();
            Callback::from(move |e: MouseEvent| onselect.emit(e.into()))
        };
        let onkeyup = {
            let onselect = onselect.clone();
            Callback::from(move |e: KeyboardEvent| onselect.emit(e.into()))
        };

        // Blocking drag and drop and ctrl Z
        let onkeydown = Callback::from(|event: KeyboardEvent| {
            if (event.ctrl_key() || event.meta_key()) && (event.key() == "z" || event.key() == "y")
            {
                event.prevent_default();
            }
        });
        let block_drag = Callback::from(|event: DragEvent| event.prevent_default());

        html! {
            <div style="font-family: sans-serif; max-width: 900px; margin: 20px auto;">
                <h2>{ format!("Collaborative editor ({})", self.agent_name) }</h2>

                <textarea
                    ref={self.textarea_ref.clone()}
                    value={self.text_content.clone()}
                    oninput={oninput}
                    onmouseup={onmouseup}
                    onkeyup={onkeyup}
                    onkeydown={onkeydown}
                    ondragstart={block_drag.clone()}
                    ondrop={block_drag}
                    style="width: 100%; height: 400px; padding: 15px; font-family: monospace; font-size: 14px;"
                    placeholder="Type here to test synchronization..."
                />

                <div style="margin-top: 10px; padding: 10px; background: #f0f0f0; border-radius: 4px;">
                    <strong>{"Info:"}</strong>
                    { format!(" Length: {} chars | Local Ops: {}", self.doc.get_len(), self.op_counter) }
                </div>
            </div>
        }
    }

    /// Post-render lifecycle hook.
    /// Crucial for managing the cursor position (Selection Range).
    ///
    /// When Yew re-renders the textarea (because `self.text_content` changed),
    /// the browser often resets the cursor to the end or loses position.
    /// We manually restore the calculated cursor position here.
    fn rendered(&mut self, _ctx: &Context<Self>, _first_render: bool) {
        if let Some(textarea) = self.textarea_ref.cast::<HtmlTextAreaElement>() {
            let intended_start = self.input_handler.last_sel_start;
            let intended_end = self.input_handler.last_sel_end;

            textarea
                .set_selection_range(intended_start as u32, intended_end as u32)
                .ok();
        }
    }
}

fn main() {
    std::panic::set_hook(Box::new(console_error_panic_hook::hook));
    wasm_logger::init(wasm_logger::Config::default());
    yew::Renderer::<App<DocumentTree>>::new().render();
}
