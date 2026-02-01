use bincode;
use log::{info, trace};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::{mem, usize};

/// Represents a unique identifier for an item (character) in the document.
///
/// This enum allows distinguishing between the virtual end of the file and standard
/// items created by agents.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize, Hash)]
pub enum Id {
    /// Virtual end of file sentinel.
    /// This is often used as a reference point for appending text at the end.
    EndOfFile,

    Common {
        /// Unique ID of the user
        agent: String,

        /// A monotonically increasing counter specific to the agent.
        /// The combination of (agent, counter) ensures global uniqueness.
        counter: usize,
    },
}

/// Represents the atomic unit of the document (usually a single character).
///
/// It contains the content, its unique Id, its deletion status (tombstone),
/// and the context (neighbors) at the moment of insertion, which is crucial for
/// the CRDT conflict resolution logic.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    content: char,
    pub id: Id,

    /// Dependencies
    origin_left: Option<Id>,
    origin_right: Option<Id>,

    /// Tombstone flag: true if deleted but kept for causal consistency.
    pub deleted: bool,
}

/// Result of a remote insertion attempt.
pub enum InsertInstructionResult {
    /// Dependency missing: Right neighbor not found yet.
    OriginRightNotFound(Id),
    /// Dependency missing: Left neighbor not found yet.
    OriginLeftNotFound(Id),
    /// Success: Item inserted at index.
    InsertAt(usize),
}

/// Result of a remote deletion attempt.
#[derive(Clone)]
pub enum DeleteInstructionResult {
    /// Target ID not found (likely arrived out-of-order).
    NotFound,
    /// Target already deleted.
    AlreadyDeleted,
    /// Success: Deleted at index.
    DeletedAt(usize),
}

/// Defines the core behavior of the CRDT document.
///
/// This trait abstracts the underlying CRDT data structure
/// and provides two distinct sets of methods:
/// 1. **Local Operations**: Called by the UI (handle_input). They generate `Items` or `Ids` to broadcast.
/// 2. **Remote Instructions**: Called by the Network. They integrate changes from other peers.
pub trait Document {
    // =========================================================================
    // STANDARD METHODS
    // =========================================================================

    /// Creates a new, empty document instance.
    fn create_new_doc(name: String) -> Self;

    /// Get the visual content of the document as a String
    fn get_string_content(&self) -> String;

    /// Get the visual content of the document as a slice of char
    fn get_char_content(&mut self) -> &[char];

    /// Returns the name/owner of the document.
    fn get_name(&self) -> String;

    /// Returns the number of *visible* (non-deleted) characters in the document.
    fn get_len(&self) -> usize;

    /// Returns a vector containing all the serialized items (even deleted) of the document.
    /// We use serialization to avoid cloning the items, and having lighter memorie to manage
    /// Used for sending the whole tree to new comers
    fn get_all_items(&self) -> Vec<u8>;

    /// Returns a vector containing all the reference items (even deleted) of the document.
    /// We use references to avoid cloning the items, and having lighter memorie to manage
    /// Used for comparing the whole tree with new comers
    fn get_all_items_references(&self) -> Vec<&Item>;

    // =========================================================================
    // LOCAL OPERATIONS (User Input)
    // =========================================================================

    /// Inserts a **single** character locally at a specific visual index.
    ///
    /// # Returns
    /// Returns the created `Item` containing the content and its ID, which must be unique.
    /// This item must be broadcast to other peers.
    fn insert(&mut self, index: usize, content: char, id: Id) -> Item;

    /// Deletes a **single** character locally at a specific visual index.
    ///
    /// # Returns
    /// Returns the `Id` of the deleted item to broadcast, or `None` if the element is already deleted.
    fn delete(&mut self, index: usize) -> Option<Id>;

    /// Optimized **batch** insertion (e.g., pasting text).
    ///
    /// Unlike single `insert`, this method handles ID generation internally to ensure
    /// sequential monotonicity for the whole block.
    ///
    /// # Returns
    /// A tuple containing:
    /// * `Vec<Item>`: The list of created items to broadcast.
    /// * `usize`: The updated value of the local counter.
    fn insert_multiple(
        &mut self,
        index: usize,
        content: Vec<char>,
        counter: usize,
        agent: &str,
    ) -> (Vec<Item>, usize);

    /// Optimized **batch** deletion (e.g., deleting a selection).
    ///
    /// # Arguments
    /// * `index` - The starting visual index.
    /// * `length_to_delete` - The number of characters to delete.
    ///
    /// # Returns
    /// A vector of `Id`s corresponding to the deleted characters.
    fn delete_multiple(&mut self, index: usize, length_to_delete: usize) -> Vec<Id>;

    // =========================================================================
    // REMOTE OPERATIONS (Network Instructions)
    // =========================================================================

    /// Integrates a remote **single** insertion operation.
    ///
    /// This method attempts to insert an item received from a peer. It checks for
    /// causal consistency on `origin_left` and `origin_right`.
    ///
    /// # Returns
    /// * `InsertAt(usize)`: Success, the item was inserted at the given index.
    /// * `Origin...NotFound(Id)`: Failure, a dependency is missing.
    fn insert_instruction(&mut self, item: Item) -> InsertInstructionResult;

    /// Integrates a **batch** of remote insertions.
    /// Similar to `insert_instruction` but optimized for vectors of items.
    fn insert_multiple_instruction(&mut self, items: Vec<Item>) -> InsertInstructionResult;

    /// Integrates a **single** remote deletion operation.
    ///
    /// It marks the item associated with the given `Id` as deleted (tombstone).
    ///
    /// # Returns
    /// * `DeletedAt(usize)` : Success, the item was deleted at the given index.
    /// * `NotFound` : Failure, dependency is missing (the item wasn't inserted yet)
    /// * `AlreadyDeleted` : Failure, the item was already deleted (we might do nothing)
    fn delete_instruction(&mut self, id: Id) -> DeleteInstructionResult;

    /// Integrates a **batch** of remote deletions.
    ///
    /// Efficiently processes a list of IDs to delete.
    ///
    /// # Returns
    /// A vector of results corresponding to each input ID, indicating if it was
    /// successfully deleted, already deleted, or not found.
    fn delete_multiple_instruction(&mut self, ids: Vec<Id>) -> Vec<DeleteInstructionResult>;

    /// Populates the document with an initial batch of items.
    ///
    /// This method is designed to be used during the synchronization phase, specifically
    /// when receiving a full state snapshot (`FullSync`) from a peer.
    fn insert_initial_content(&mut self, items: Vec<Item>);
}

/// Represents a node in the document tree.
///
/// The tree is composed of:
/// * **Internal nodes**: Responsible for routing and counting weights (number of visible characters).
/// * **Leaves**: Hold the actual atomic `Item` (character).
#[derive(Debug)]
enum Node {
    Internal {
        ///number of node non-deleted in this subtree
        weight: usize,
        children: Vec<Node>,
    },
    Leaf {
        item: Item,
    },
}

/// A trait to abstract text collection.
/// Allows `collect_text_recursive` to work with both `String` and `Vec<char>`.
trait TextBuffer {
    /// Appends the character `c` to the buffer.
    fn push_char(&mut self, c: char);
}

impl TextBuffer for String {
    fn push_char(&mut self, c: char) {
        self.push(c);
    }
}

impl TextBuffer for Vec<char> {
    fn push_char(&mut self, c: char) {
        self.push(c);
    }
}

impl Node {
    /// Returns the number of *visible* (non-deleted) leaves in this subtree.
    ///
    /// For a Leaf, returns 1 if alive, 0 if deleted.
    /// For an Internal node, returns the contained weight.
    fn get_weight(&self) -> usize {
        match self {
            Node::Internal { weight, .. } => *weight,
            Node::Leaf { item } => {
                if item.deleted {
                    0
                } else {
                    1
                }
            }
        }
    }

    /// Debug helper to verify that the contained `weight` matches the actual number of live leaves.
    /// Panics if a corruption is detected. Active only in `debug_assertions`.
    fn check_weight_integrity(&self) -> usize {
        #[cfg(debug_assertions)]
        {
            match self {
                Node::Leaf { item } => {
                    if item.deleted {
                        return 0;
                    } else {
                        return 1;
                    }
                }
                Node::Internal { weight, children } => {
                    let sum: usize = children.iter().map(|c| c.check_weight_integrity()).sum();
                    assert_eq!(
                        *weight, sum,
                        "WEIGHT CORRUPTION DETECTED! Stored: {}, Real: {}",
                        weight, sum
                    );
                    return sum;
                }
            }
        }
        0
    }

    /// Reconstructs the visible text by traversing the tree.
    ///
    /// Collect all the characters that are alive in a given subtree, with a prefix traverse
    /// and add them in order in the buffer.
    /// Stop when all following characters are dropped
    fn collect_text_recursive<Buffer>(&self, buffer: &mut Buffer, remaining: &mut usize)
    where
        Buffer: TextBuffer,
    {
        // all remaining characters are empty, so we can skip them
        if *remaining == 0 {
            return;
        }

        match self {
            Node::Internal { weight, children } => {
                // If the node is empty, we can skip it
                if *weight == 0 {
                    return;
                }

                for child in children {
                    child.collect_text_recursive(buffer, remaining);
                    // If we have collected all the alive characters, we can break the loop here
                    if *remaining == 0 {
                        return;
                    }
                }
            }

            Node::Leaf { item } => {
                if !item.deleted {
                    buffer.push_char(item.content);
                    *remaining -= 1;
                }
            }
        }
    }

    /// Recursively searches for an item by `Id`.
    ///
    /// If found, it fills `path` with the indices to reach the node and returns the item.
    fn find_item_and_path<'a>(&'a self, path: &mut Vec<usize>, id: &Id) -> Option<&'a Item> {
        match self {
            Node::Internal { children, .. } => {
                for (index, child) in children.iter().enumerate() {
                    path.push(index);
                    if let Some(item) = child.find_item_and_path(path, id) {
                        return Some(item);
                    } else {
                        //if not found, we backtrack
                        path.pop();
                    }
                }
                None
            }
            Node::Leaf { item } => {
                if item.id == *id {
                    Some(item)
                } else {
                    None
                }
            }
        }
    }

    /// Helper: returns `true` if the ID exists in the tree, and fills `path`.
    fn find_path_to_id(&self, path: &mut Vec<usize>, id: &Id) -> bool {
        self.find_item_and_path(path, id).is_some()
    }

    /// Collects *all* items (including deleted ones and EOF) in traversal order.
    /// Also builds a map linking each `Id` to its index in the returned vector.
    fn retrieve_items<'a>(
        &'a self,
        items_contained: &mut Vec<&'a Item>,
        id_to_index: &mut HashMap<&'a Id, usize>,
    ) {
        match self {
            Node::Leaf { item } => {
                id_to_index.insert(&item.id, items_contained.len());
                items_contained.push(item);
            }

            Node::Internal { children, .. } => {
                for child in children {
                    child.retrieve_items(items_contained, id_to_index);
                }
            }
        }
    }

    /// Helper: fills `path` and retrieves the `deleted` status of the target `Id`.
    fn find_path_to_id_delete(&self, path: &mut Vec<usize>, id: &Id, deleted: &mut bool) -> bool {
        if let Some(item) = self.find_item_and_path(path, id) {
            *deleted = item.deleted;
            true
        } else {
            false
        }
    }

    /// Deletes a range of characters based on visual index.
    ///
    /// Recursively updates weights and marks items as deleted.
    ///
    /// # Arguments
    /// * `index` - The relative visual index in the current subtree.
    /// * `length_to_delete` - Number of characters left to delete.
    /// * `supressed_ids ` - Vector of deleted ids
    fn delete_multiple_indexes(
        &mut self,
        index: &mut usize,
        length_to_delete: &mut usize,
        supressed_ids: &mut Vec<Id>,
    ) -> usize {
        if *length_to_delete == 0 {
            return 0;
        }
        match self {
            Node::Internal { weight, children } => {
                let mut number_suppressed = 0; // Used to know how many children we deleted in the subtree
                for child in children {
                    let child_weight = child.get_weight();

                    // Skip subtrees completely before the target index
                    if child_weight <= *index {
                        *index -= child_weight
                    } else {
                        let suppressed_children =
                            child.delete_multiple_indexes(index, length_to_delete, supressed_ids);
                        *weight -= suppressed_children;
                        number_suppressed += suppressed_children;

                        if *length_to_delete == 0 {
                            return number_suppressed;
                        }
                    }
                }
                return number_suppressed;
            }
            Node::Leaf { item } => {
                //We shouldn't explore a leaf if we didn't arrive to the target index
                assert_eq!(*index, 0, "Retrieve a leaf with non-zero index!");
                if !item.deleted {
                    item.deleted = true;
                    *length_to_delete -= 1;
                    supressed_ids.push(item.id.clone());
                    return 1;
                };
                return 0;
            }
        }
    }

    /// Batch deletion based on a set of IDs.
    ///
    /// Stops traversal early if `remaining_to_find` reaches 0.
    ///
    /// # Arguments
    /// * `id_to_index` - A map linking id to the corresponding index in `results`
    /// * `results` - The vector of results for each targeted id. Initially fills with NotFound
    /// * `current_index` - The current visual index computed through the traversal. Initially 0.
    /// * `remaining_to_find` - Number of remaining elements to find, to end earlier
    ///
    /// # Returns
    /// The number of characters actually deleted in this subtree (weight delta).
    fn delete_multiple_ids(
        &mut self,
        id_to_index: &HashMap<Id, usize>,
        results: &mut Vec<DeleteInstructionResult>,
        current_index: &mut usize,
        remaining_to_find: &mut usize,
    ) -> usize {
        match self {
            Node::Internal { weight, children } => {
                let mut suppressed_children = 0; // Used to know how many children are deleted for weight updates
                for child in children {
                    suppressed_children += child.delete_multiple_ids(
                        &id_to_index,
                        results,
                        current_index,
                        remaining_to_find,
                    );
                    if *remaining_to_find == 0 {
                        break;
                    }
                }
                //weight update
                *weight -= suppressed_children;
                return suppressed_children;
            }

            Node::Leaf { item } => {
                if let Some(idx) = id_to_index.get(&item.id) {
                    let result_slot = results
                        .get_mut(*idx)
                        .expect("Index retrieved in the hashtable should not exceed the size!");

                    if item.deleted {
                        *result_slot = DeleteInstructionResult::AlreadyDeleted;
                        return 0;
                    } else {
                        item.deleted = true;
                        *remaining_to_find -= 1;
                        *result_slot = DeleteInstructionResult::DeletedAt(*current_index);
                        *current_index += 1;
                        return 1;
                    }
                } else if !item.deleted {
                    // If the item wasn't a target one, we should although update
                    // current index to have an accurate index
                    *current_index += 1;
                }
                return 0;
            }
        }
    }
}

#[derive(Debug)]
pub struct DocumentTree {
    root: Node,

    //content_as_char isn't optimized, because it was added to document afterwards
    content_as_char: Vec<char>,

    name: String,
}

impl DocumentTree {
    /// Finds the unique `Id` of the character located at the given visual index.
    ///
    /// # Arguments
    /// * `target_index` - The visual index (0-based) to search for.
    ///
    /// # Returns
    /// * `Some(Id)` if the index is within bounds.
    /// * `None` if the index is greater than or equal to the total document length.
    pub fn find_id_at_index(&self, target_index: usize) -> Option<Id> {
        let mut current_node: &Node = &self.root;
        let mut offset_counter: usize = target_index;

        if target_index >= self.root.get_weight() {
            return None;
        }

        loop {
            match current_node {
                Node::Leaf { item } => {
                    // If it is the leaf, it must be the searched item (It might be EOF)
                    return Some(item.id.clone());
                }

                Node::Internal { children, .. } => {
                    let mut found_child = false;
                    for child in children {
                        let child_weight = child.get_weight();

                        if offset_counter < child_weight {
                            // The target is inside this child's subtree
                            current_node = child;
                            found_child = true;
                            break;
                        } else {
                            // The target is to the right, skip this subtree
                            // and adjust index relative to the next child
                            offset_counter -= child_weight;
                        }
                    }

                    if !found_child {
                        panic!("CRDT Integrity Error: Internal node weight mismatch.")
                    }
                }
            }
        }
    }

    /// Verifies the structural integrity of the tree (Debug only).
    ///
    /// Recursively checks that every internal node's cached weight equals
    /// the sum of its children's weights. Panics if corruption is detected.
    pub fn check_integrity(&self) {
        #[cfg(debug_assertions)]
        {
            self.root.check_weight_integrity();
        }
    }
}

impl Document for DocumentTree {
    // =========================================================================
    // STANDARD METHODS
    // =========================================================================

    fn create_new_doc(name: String) -> Self {
        // We initialize the tree with a specific "End Of File" (EOF) node.
        // This ensures that we always have a "right neighbor" when inserting at the end.
        let eof_item = Item {
            id: Id::EndOfFile,
            content: '\0',
            origin_left: None,
            origin_right: None,
            deleted: false,
        };

        DocumentTree {
            root: Node::Internal {
                weight: 1,
                children: vec![Node::Leaf { item: eof_item }],
            },
            content_as_char: Vec::new(),
            name: name,
        }
    }

    fn get_name(&self) -> String {
        self.name.clone()
    }

    fn get_string_content(&self) -> String {
        let mut char_length = self.get_len();

        // The capacity of a string is in byte, and a char can have up to 4 bytes
        let mut buffer = String::with_capacity(4 * char_length);
        self.root
            .collect_text_recursive(&mut buffer, &mut char_length);
        buffer.shrink_to_fit();
        buffer
    }

    fn get_char_content(&mut self) -> &[char] {
        let mut char_length = self.get_len();

        let mut buffer: Vec<char> = Vec::with_capacity(char_length);
        self.root
            .collect_text_recursive(&mut buffer, &mut char_length);
        self.content_as_char = buffer;
        &self.content_as_char
    }

    fn get_len(&self) -> usize {
        //We need to remove the end of file character
        self.root.get_weight() - 1
    }

    fn get_all_items(&self) -> Vec<u8> {
        let nb_items = self.get_len();
        let mut items_contained = Vec::with_capacity(nb_items);
        let mut id_to_index = HashMap::with_capacity(nb_items);
        self.root
            .retrieve_items(&mut items_contained, &mut id_to_index);

        // Delete the EOF
        let _ = items_contained.pop();

        let config = bincode::config::standard();
        bincode::serde::encode_to_vec(items_contained, config).unwrap()
    }

    fn get_all_items_references(&self) -> Vec<&Item> {
        let nb_items = self.get_len();
        let mut items_contained = Vec::with_capacity(nb_items);
        let mut id_to_index = HashMap::with_capacity(nb_items);
        self.root
            .retrieve_items(&mut items_contained, &mut id_to_index);

        // Delete the EOF
        let _ = items_contained.pop();
        items_contained
    }

    // =========================================================================
    // LOCAL OPERATIONS (User Input)
    // =========================================================================

    fn insert(&mut self, index: usize, content: char, id: Id) -> Item {
        info!(
            ">>> INSERT LOCAL Call from {}: index={}, content='{}', root_weight={}",
            self.name,
            index,
            content,
            self.root.get_weight()
        );

        // Resolution of Dependencies (Origin Left / Origin Right)
        // We need to find who are the neighbors to maintain the CRDT structure.
        let origin_right = self
            .find_id_at_index(index)
            .expect("Critical: Index out of bounds or tree corrupted (EOF missing?)");

        // To retrieve the origin_left, we need to know what is the first leaf at the left of
        // origin right (even deleted), so we can't use find_id_at_index.
        let mut items_contained = Vec::with_capacity(self.get_len());
        let mut id_to_index = HashMap::with_capacity(self.get_len());
        self.root
            .retrieve_items(&mut items_contained, &mut id_to_index);

        let origin_right_index = id_to_index
            .get(&origin_right)
            .expect("retrieve_items corruption : origin right should be in hashtable");

        // optimizable by, when retrieving the right index, also retrieving the element just at its left
        // (going up in the tree)
        let origin_left = if *origin_right_index == 0 {
            None
        } else {
            Some(
                items_contained
                    .get(origin_right_index - 1)
                    .unwrap()
                    .id
                    .clone(),
            )
        };

        let item_to_insert = Item {
            content: content,
            id: id,
            origin_left: origin_left,
            origin_right: Some(origin_right.clone()),
            deleted: false,
        };

        let leaf_to_insert = Node::Leaf {
            item: item_to_insert.clone(),
        };

        // We traverse the tree down to target while incrementing weights
        let mut path_to_right_origin = Vec::new();
        self.root
            .find_path_to_id(&mut path_to_right_origin, &origin_right);

        let mut current_node = &mut self.root;
        for idx in &path_to_right_origin {
            if let Node::Internal { weight, children } = current_node {
                *weight += 1;
                current_node = children
                    .get_mut(*idx)
                    .expect("find_path_to_id corruption : Should be a node at this index");
            } else {
                panic!("Should be an internal! ")
            }
        }

        if let Node::Leaf { .. } = current_node {
            // We insert at the left of the right node
            // Split the node
            let tmp_internal = Node::Internal {
                weight: 0,
                children: Vec::new(),
            };
            let old_leaf = mem::replace(current_node, tmp_internal);

            // We split the current node into a node with 2 leaves
            let new_node = Node::Internal {
                weight: 1 + old_leaf.get_weight(),
                children: vec![leaf_to_insert, old_leaf],
            };

            let _ = mem::replace(current_node, new_node);

            //Checking weight after insertion
            #[cfg(debug_assertions)]
            self.check_integrity();

            trace!("\n\n{:#?}\n\n", self.root);

            return item_to_insert;
        } else {
            panic!("Should be a leaf");
        }
    }

    fn delete(&mut self, index: usize) -> Option<Id> {
        info!(
            "*** DELETE LOCAL from {} : index = {} ***",
            self.name, index
        );

        // Find the path to the node corresponding to the visual index
        let mut offset_counter = index;
        if index >= self.get_len() {
            panic!("Index out of bounds");
        }

        // Path is used to retrieve the node afterwards without needing references to whole vectors
        let mut path: Vec<usize> = Vec::new();

        // We open a block so search_node is dropped after step 1
        {
            let mut search_node: &Node = &self.root;
            loop {
                match search_node {
                    Node::Leaf { item } => {
                        assert_ne!(item.id, Id::EndOfFile, "Trying to locally delete EOF!");
                        if item.deleted {
                            // Item is already deleted
                            return None;
                        }
                        break;
                    }

                    Node::Internal { children, .. } => {
                        let mut found_child_index = None;

                        for (i, child) in children.iter().enumerate() {
                            let child_weight = child.get_weight();

                            if offset_counter < child_weight {
                                // We store the index to have a permanent reference to the child that we want to explore
                                found_child_index = Some(i);
                                break;
                            } else {
                                offset_counter -= child_weight;
                            }
                        }

                        if let Some(i) = found_child_index {
                            search_node = &children[i];
                            path.push(i);
                        } else {
                            panic!("Index not found")
                        }
                    }
                }
            }
        }

        // We traverse down the tree down to the target node, decreasing weights, to hold
        // a mutable reference to it
        let mut current_node = &mut self.root;
        for index in path {
            match current_node {
                Node::Internal { weight, children } => {
                    *weight -= 1;
                    current_node = children
                        .get_mut(index)
                        .expect("All the indexes in path should be valid");
                }

                Node::Leaf { .. } => {
                    panic!("Shouldn't be a Leaf!")
                }
            }
        }

        match current_node {
            Node::Internal { .. } => {
                panic!("Should be a Leaf!")
            }

            Node::Leaf { item } => {
                item.deleted = true;
                Some(item.id.clone())
            }
        }
    }

    fn insert_multiple(
        &mut self,
        index: usize,
        content: Vec<char>,
        counter: usize,
        agent: &str,
    ) -> (Vec<Item>, usize) {
        info!(
            ">>> INSERT MULTIPLE LOCAL Call from {}: index={}, content='{:#?}', root_weight={}",
            self.name,
            index,
            content,
            self.root.get_weight()
        );

        // 1. Dependency Resolution (Right Origin)
        // Same logic as simple insert: find the visual successor.
        let origin_right = self
            .find_id_at_index(index)
            .expect("Critical: Index out of bounds or tree corrupted (EOF missing?)");

        // 2. Dependency Resolution (Left Origin)
        let mut items_contained = Vec::with_capacity(self.get_len());
        let mut id_to_index = HashMap::with_capacity(self.get_len());
        self.root
            .retrieve_items(&mut items_contained, &mut id_to_index);

        let origin_right_index = id_to_index
            .get(&origin_right)
            .expect("retrieve_items corruption : origin right should be in hashtable");

        let origin_left = if *origin_right_index == 0 {
            None
        } else {
            Some(
                items_contained
                    .get(origin_right_index - 1)
                    .unwrap()
                    .id
                    .clone(),
            )
        };

        //All the items will have the previous items as their parent but share the same right origin, which should lead to no conflicts
        let mut items_to_insert = Vec::with_capacity(content.len());

        let mut current_left = origin_left.clone();
        let mut local_counter = counter;

        for c in content {
            let new_id = Id::Common {
                agent: agent.to_string(),
                counter: local_counter,
            };

            let new_item = Item {
                content: c,
                id: new_id.clone(),
                // The left origin is the previous character we just created (or the initial origin_left)
                origin_left: current_left.clone(),
                origin_right: Some(origin_right.clone()),
                deleted: false,
            };

            local_counter += 1;
            // Update current_left so the next char attaches to this one
            current_left = Some(new_id);

            items_to_insert.push(new_item);
        }

        let items_weight = items_to_insert.len();

        let tree_to_insert = Node::Internal {
            weight: items_weight,
            children: items_to_insert
                .iter()
                .map(|item| Node::Leaf { item: item.clone() })
                .collect(),
        };

        let mut path_to_right_origin = Vec::new();
        self.root
            .find_path_to_id(&mut path_to_right_origin, &origin_right);

        let mut current_node = &mut self.root;
        for idx in &path_to_right_origin {
            if let Node::Internal { weight, children } = current_node {
                *weight += items_weight;
                current_node = children
                    .get_mut(*idx)
                    .expect("find_path_to_id corruption : Should be a node at this index");
            } else {
                panic!("Should be an internal! ")
            }
        }

        if let Node::Leaf { .. } = current_node {
            // We insert at the left of the right node
            // Split the node
            let tmp_internal = Node::Internal {
                weight: 0,
                children: Vec::new(),
            };
            let old_leaf = mem::replace(current_node, tmp_internal);

            // We split the current node into a node with the new items and the old leaf
            let new_node = Node::Internal {
                weight: items_weight + old_leaf.get_weight(),
                children: vec![tree_to_insert, old_leaf],
            };

            let _ = mem::replace(current_node, new_node);

            //Checking weight after insertion
            #[cfg(debug_assertions)]
            self.check_integrity();

            trace!("\n\n{:#?}\n\n", self.root);

            return (items_to_insert, local_counter);
        } else {
            panic!("Should be a leaf");
        }
    }

    fn delete_multiple(&mut self, index: usize, length_to_delete: usize) -> Vec<Id> {
        info!(
            "/// DELETE MULTIPLE LOCAL Call from {}: index={}, length to delete='{}', root_weight={}",
            self.name,
            index,
            length_to_delete,
            self.root.get_weight()
        );
        let mut suppressed_ids = Vec::with_capacity(length_to_delete);

        //giving mutability to variables
        let mut index = index;
        let mut length_to_delete = length_to_delete;
        self.root
            .delete_multiple_indexes(&mut index, &mut length_to_delete, &mut suppressed_ids);
        suppressed_ids.shrink_to_fit();

        //Checking weight after deletion
        #[cfg(debug_assertions)]
        self.check_integrity();

        suppressed_ids
    }

    // =========================================================================
    // REMOTE OPERATIONS (Network Instructions)
    // =========================================================================

    fn insert_instruction(&mut self, item_to_insert: Item) -> InsertInstructionResult {
        use InsertInstructionResult::{InsertAt, OriginLeftNotFound, OriginRightNotFound};

        info!(
            "=== INSERT INSTRUCTION from {}: '{:?}' (ID: {:?}) ===",
            self.name, item_to_insert.content, item_to_insert.id
        );

        let mut items_contained = Vec::with_capacity(self.get_len() + 1);
        let mut id_to_index = HashMap::with_capacity(self.get_len() + 1);

        // Flatten tree to allow random access for dependency checks.
        self.root
            .retrieve_items(&mut items_contained, &mut id_to_index);

        // Checking if EOF is there
        #[cfg(debug_assertions)]
        assert_eq!(
            id_to_index.get(&Id::EndOfFile),
            Some(items_contained.len() - 1).as_ref(),
            "Corruption logic: EOF missing"
        );

        // Checking dependencies
        if let Some(ol) = &item_to_insert.origin_left {
            if !id_to_index.contains_key(ol) {
                return OriginLeftNotFound(ol.clone());
            }
        };
        if let Some(or) = &item_to_insert.origin_right {
            if !id_to_index.contains_key(or) {
                return OriginRightNotFound(or.clone());
            }
        };

        // get_right_rank is used to easily compare option_Id to know where to insert
        let get_right_rank = |opt_id: &Option<Id>| -> usize {
            match opt_id {
                Some(id) => *id_to_index.get(id).unwrap(),
                None => usize::MAX,
            }
        };
        let my_right_rank = get_right_rank(&item_to_insert.origin_right);

        let mut target_insertion_index;

        if let Some(my_ol) = &item_to_insert.origin_left {
            // CASE A : There's an origin left, so we insert in the middle of the tree
            let my_origin_left_idx = *id_to_index.get(my_ol).unwrap();

            // Starting search after origin left (going left to right)
            target_insertion_index = my_origin_left_idx + 1;

            while target_insertion_index < items_contained.len() {
                let current_item = items_contained[target_insertion_index];

                // We must be at the left of origin_right
                if let Some(right_id) = &item_to_insert.origin_right {
                    if current_item.id == *right_id {
                        break;
                    }
                }

                let current_ol_idx_opt = current_item
                    .origin_left
                    .as_ref()
                    .map(|id| *id_to_index.get(id).unwrap());

                match current_ol_idx_opt {
                    Some(current_ol_idx) => {
                        if current_ol_idx > my_origin_left_idx {
                            // We are at the right of this node, we continue the scan
                            target_insertion_index += 1;
                            continue;
                        } else if current_ol_idx < my_origin_left_idx {
                            // We are just at the left of this node, we stop the scan
                            break;
                        }
                    }
                    None => {
                        // The current node was a node inserted at index 0.
                        // As our left origin was at the left of it, that means our left origin is more recent, and we must insert before this one.
                        break;
                    }
                }

                // Sibling case: Same origin left, we need to compare origin right
                let current_right_rank = get_right_rank(&current_item.origin_right);

                // We are at the right of this node, we continue the scan
                if current_right_rank < my_right_rank {
                    target_insertion_index += 1;
                }
                // We are just at the left of this node, we stop the scan
                else if current_right_rank > my_right_rank {
                    break;
                } else {
                    // Same origin right, we have to compare Id as a tie breaker
                    if item_to_insert.id < current_item.id {
                        break;
                    } else {
                        target_insertion_index += 1;
                    }
                }
            }
        } else {
            // CASE B : There's no origin left, we want to insert at index 0
            target_insertion_index = 0; // start at the absolute beginning (going left to right)

            while target_insertion_index < items_contained.len() {
                let current_item = items_contained[target_insertion_index];

                // We must be at the left of origin_right
                if let Some(right_id) = &item_to_insert.origin_right {
                    if current_item.id == *right_id {
                        break;
                    }
                }

                // If the item has an origin left, that means we already compared to an item that is the parent of this node
                // which has origin left = None (insert at the index 0) and we had to skip it, so
                // we also skip all these nodes
                if current_item.origin_left.is_some() {
                    target_insertion_index += 1;
                    continue;
                }

                // Here, the node also has no origin left, so we need to compare right origin to know
                // if we are at the right of it or at the left of its children
                let current_right_rank = get_right_rank(&current_item.origin_right);

                // Here, the comparisons are the same as in case A
                if current_right_rank < my_right_rank {
                    target_insertion_index += 1;
                } else if current_right_rank > my_right_rank {
                    break;
                } else {
                    if item_to_insert.id < current_item.id {
                        break;
                    } else {
                        target_insertion_index += 1;
                    }
                }
            }
        }

        let (neighbor_id, insert_left_of_neighbor) =
            if target_insertion_index < items_contained.len() {
                // By default, we insert at the left of the target node
                (items_contained[target_insertion_index].id.clone(), true)
            } else {
                panic!("Trying to insert at last index (EOF missing?)")
            };

        // We do not need the flat array anymore, and we release the references to the id and the items in the tree to have mutable references on nodes
        drop(id_to_index);
        drop(items_contained);

        let mut path_to_neighbor = Vec::new();
        if !self
            .root
            .find_path_to_id(&mut path_to_neighbor, &neighbor_id)
        {
            panic!("Neighbor ID not found in tree");
        }

        let mut current_node = &mut self.root;
        let mut computed_index = 0;

        // Updating the weights of the ancestors, stopping at the parent of the target node
        // Also computing the index in the text
        for &idx in &path_to_neighbor[..path_to_neighbor.len() - 1] {
            if let Node::Internal { weight, children } = current_node {
                *weight += 1;
                for sibling in &children[..idx] {
                    computed_index += sibling.get_weight();
                }
                current_node = children.get_mut(idx).unwrap();
            } else {
                panic!("Path traversal error");
            }
        }

        // Doing the insertion in the parent
        if let Node::Internal { weight, children } = current_node {
            *weight += 1;
            let idx_to_insert = if insert_left_of_neighbor {
                *path_to_neighbor.last().unwrap()
            } else {
                *path_to_neighbor.last().unwrap() + 1
            };

            for sibling in &children[0..idx_to_insert] {
                computed_index += sibling.get_weight();
            }

            let node_to_insert = Node::Leaf {
                item: item_to_insert,
            };
            children.insert(idx_to_insert, node_to_insert);

            //checking weights after insertion
            #[cfg(debug_assertions)]
            self.check_integrity();

            // Print the tree
            trace!("Tree state after instruction:\n{:#?}", self.root);
            InsertAt(computed_index)
        } else {
            panic!("Parent node shouldn't be a leaf");
        }
    }

    fn insert_multiple_instruction(&mut self, items: Vec<Item>) -> InsertInstructionResult {
        use InsertInstructionResult::{InsertAt, OriginLeftNotFound, OriginRightNotFound};

        if items.is_empty() {
            return InsertAt(0);
        }

        // We use the first item to determine the position of the whole batch
        let head_item = items.first().unwrap();

        // Print insert instruction with parameters
        info!(
            "=== BATCH INSERT INSTRUCTION from {}: '{}' items (First ID: {:?}) ===",
            self.name,
            items.len(),
            head_item.id
        );

        let mut items_contained = Vec::with_capacity(self.get_len() + 1);
        let mut id_to_index = HashMap::with_capacity(self.get_len() + 1);

        // Flatten tree to allow random access for dependency checks.
        self.root
            .retrieve_items(&mut items_contained, &mut id_to_index);

        #[cfg(debug_assertions)]
        assert_eq!(
            id_to_index.get(&Id::EndOfFile),
            Some(items_contained.len() - 1).as_ref(),
            "Corruption logic: EOF missing"
        );

        // Checking dependencies
        // We only check the dependencies for the first item.
        // Subsequent items in the batch depend on previous items in the same batch, so they are valid by definition if the batch is intact.
        if let Some(ol) = &head_item.origin_left {
            if !id_to_index.contains_key(ol) {
                return OriginLeftNotFound(ol.clone());
            }
        };
        if let Some(or) = &head_item.origin_right {
            if !id_to_index.contains_key(or) {
                return OriginRightNotFound(or.clone());
            }
        };

        // get_right_rank is used to easily compare option_Id to know where to insert
        let get_right_rank = |opt_id: &Option<Id>| -> usize {
            match opt_id {
                Some(id) => *id_to_index.get(id).unwrap(),
                None => usize::MAX,
            }
        };
        let my_right_rank = get_right_rank(&head_item.origin_right);

        let mut target_insertion_index;

        if let Some(my_ol) = &head_item.origin_left {
            // CASE A : There's an origin left, so we insert in the middle of the tree
            let my_origin_left_idx = *id_to_index.get(my_ol).unwrap();

            // Starting search after origin left
            target_insertion_index = my_origin_left_idx + 1;

            while target_insertion_index < items_contained.len() {
                let current_item = items_contained[target_insertion_index];

                // We must be at the left of origin_right
                if let Some(right_id) = &head_item.origin_right {
                    if current_item.id == *right_id {
                        break;
                    }
                }

                let current_ol_idx_opt = current_item
                    .origin_left
                    .as_ref()
                    .map(|id| *id_to_index.get(id).unwrap());

                match current_ol_idx_opt {
                    Some(current_ol_idx) => {
                        if current_ol_idx > my_origin_left_idx {
                            // We are at the right of this node, we continue the scan
                            target_insertion_index += 1;
                            continue;
                        } else if current_ol_idx < my_origin_left_idx {
                            // We are just at the left of this node, we stop the scan
                            break;
                        }
                    }
                    None => {
                        // The current node was a node inserted at index 0.
                        // As our left origin was at the left of it, that means our left origin is more recent, and we must insert before this one.
                        break;
                    }
                }

                // Sibling case: Same origin left, we need to compare origin right
                let current_right_rank = get_right_rank(&current_item.origin_right);

                // We are at the right of this node, we continue the scan
                if current_right_rank < my_right_rank {
                    target_insertion_index += 1;
                }
                // We are just at the left of this node, we stop the scan
                else if current_right_rank > my_right_rank {
                    break;
                } else {
                    // Same origin right, we have to compare Id as a tie breaker
                    if head_item.id < current_item.id {
                        break;
                    } else {
                        target_insertion_index += 1;
                    }
                }
            }
        } else {
            // CASE B : There's no origin left, we want to insert at index 0
            target_insertion_index = 0; // I start at the absolute beginning

            while target_insertion_index < items_contained.len() {
                let current_item = items_contained[target_insertion_index];

                // We must be at the left of origin_right
                if let Some(right_id) = &head_item.origin_right {
                    if current_item.id == *right_id {
                        break;
                    }
                }

                // If the item has an origin left, that means we already compared to an item that is the parent of this node
                // which has origin left = None (insert at the index 0) and we had to skip it, so
                // we also skip all these nodes
                if current_item.origin_left.is_some() {
                    target_insertion_index += 1;
                    continue;
                }

                // Here, the node also has no origin left, so we need to compare right origin to know
                // if we are at the right of it or at the left of its children
                let current_right_rank = get_right_rank(&current_item.origin_right);

                // Here, the comparisons are the same as in case A
                if current_right_rank < my_right_rank {
                    target_insertion_index += 1;
                } else if current_right_rank > my_right_rank {
                    break;
                } else {
                    if head_item.id < current_item.id {
                        break;
                    } else {
                        target_insertion_index += 1;
                    }
                }
            }
        }

        let (neighbor_id, insert_left_of_neighbor) =
            if target_insertion_index < items_contained.len() {
                // By default, we insert at the left of the target node
                (items_contained[target_insertion_index].id.clone(), true)
            } else {
                panic!("Trying to insert batch at last index (EOF missing?)")
            };

        // We do not need the flat array anymore, and we release the references
        // to the id and the items in the tree to have mutable references on nodes
        drop(id_to_index);
        drop(items_contained);

        let mut path_to_neighbor = Vec::new();
        if !self
            .root
            .find_path_to_id(&mut path_to_neighbor, &neighbor_id)
        {
            panic!("Neighbor ID not found in tree");
        }

        let mut current_node = &mut self.root;
        let mut computed_index = 0;

        // Convert Items to Nodes
        let batch_nodes: Vec<Node> = items.into_iter().map(|i| Node::Leaf { item: i }).collect();
        let batch_weight = batch_nodes.len();

        // Updating the weights of the ancestors, stopping at the parent of the target node
        // Also computing the index in the text
        for &idx in &path_to_neighbor[..path_to_neighbor.len() - 1] {
            if let Node::Internal { weight, children } = current_node {
                *weight += batch_weight; // Add the total weight of the batch
                for sibling in &children[..idx] {
                    computed_index += sibling.get_weight();
                }
                current_node = children.get_mut(idx).unwrap();
            } else {
                panic!("Path traversal error");
            }
        }

        // Doing the insertion in the parent
        if let Node::Internal { weight, children } = current_node {
            *weight += batch_weight;
            let idx_to_insert = if insert_left_of_neighbor {
                *path_to_neighbor.last().unwrap()
            } else {
                *path_to_neighbor.last().unwrap() + 1
            };

            for sibling in &children[0..idx_to_insert] {
                computed_index += sibling.get_weight();
            }

            // Efficiently insert multiple nodes at once using splice logic
            children.splice(idx_to_insert..idx_to_insert, batch_nodes);

            //checking weights after insertion
            #[cfg(debug_assertions)]
            self.check_integrity();

            // Print the tree
            trace!("Tree state after batch instruction:\n{:#?}", self.root);
            InsertAt(computed_index)
        } else {
            panic!("Parent node shouldn't be a leaf");
        }
    }

    fn delete_instruction(&mut self, id: Id) -> DeleteInstructionResult {
        use DeleteInstructionResult::{AlreadyDeleted, DeletedAt, NotFound};

        info!("NETWORK DELETE [{}]: ID {:?}", self.name, id);

        #[cfg(debug_assertions)]
        assert_ne!(id, Id::EndOfFile, "Corruption Error: Trying to delete EOF!");

        let mut deleted = false;
        let mut path = Vec::new();

        // We search for the path to the node, which gives us all the ancestors in the tree.
        // Since find_path_to_id_delete only takes an immutable reference to the root,
        // we can't update the weight and the node to delete directly.
        if !self
            .root
            .find_path_to_id_delete(&mut path, &id, &mut deleted)
        {
            return NotFound;
        }

        if deleted {
            return AlreadyDeleted;
        }

        // We retrieve the node to delete via the tree
        let mut computed_index = 0;
        let mut current_node = &mut self.root;

        for index in path {
            if let Node::Internal { weight, children } = current_node {
                // Update the weight of the ancestors
                *weight -= 1;

                // Compute the index in the text
                for child in &children[..index] {
                    computed_index += child.get_weight();
                }

                current_node = children
                    .get_mut(index)
                    .expect("Path traversal corruption: Index from path not found");
            } else {
                panic!("Path traversal error: Expected Internal node");
            }
        }

        if let Node::Leaf { item } = current_node {
            item.deleted = true;
        } else {
            panic!("Target node should be a Leaf");
        }

        #[cfg(debug_assertions)]
        self.check_integrity();

        trace!("Tree state after instruction delete:\n{:#?}", self.root);

        DeletedAt(computed_index)
    }

    fn delete_multiple_instruction(&mut self, ids: Vec<Id>) -> Vec<DeleteInstructionResult> {
        // Use a more optimized traversing function to delete multiple nodes than delete_instruction
        info!(
            "/// BATCH DELETE INSTRUCTION from {}: '{}' items (First ID: {:?}) ===",
            self.name,
            ids.len(),
            ids.first()
        );
        let mut n_ids_to_find = ids.len();

        // Initialize results with NotFound. The result should be preserved if delete_multiple_ids
        // don't find the corresponding nodes
        let mut results = vec![DeleteInstructionResult::NotFound; n_ids_to_find];

        // Mapping: ID -> Index in the 'results' vector.
        // This is crucial because the tree traversal happens in tree-order,
        // but we must return results in the order requested by the caller.
        let id_to_index: HashMap<Id, usize> = ids
            .into_iter()
            .enumerate()
            .map(|(index, id)| (id, index))
            .collect();
        let mut current_index = 0;

        // Delegate to the recursive node optimization
        // This traverses the tree ONCE for all IDs.
        self.root.delete_multiple_ids(
            &id_to_index,
            &mut results,
            &mut current_index,
            &mut n_ids_to_find,
        );

        //checking weights after deletion
        #[cfg(debug_assertions)]
        self.check_integrity();

        results
    }

    fn insert_initial_content(&mut self, items: Vec<Item>) {
        if let Node::Internal { weight, children } = &mut self.root {
            for item in &items {
                if !item.deleted {
                    *weight += 1;
                }
            }
            children.splice(0..0, items.into_iter().map(|item| Node::Leaf { item }));
        }
        #[cfg(debug_assertions)]
        self.check_integrity();
    }
}
