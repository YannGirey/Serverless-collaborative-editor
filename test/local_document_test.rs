impl DocumentFlatTree {
    // Fonction pour visualiser l'état interne du vecteur
    pub fn debug_dump(&self) {
        println!("--- ÉTAT DE L'ARÈNE ({} nœuds) ---", self.flat_tree.len());
        for (i, node) in self.flat_tree.iter().enumerate() {
            let parent_str = match node.get_parent() {
                Some(p) => format!("{}", p),
                None => "None".to_string(),
            };

            match node {
                FlatNode::Internal { weight, children, .. } => {
                    println!(" [{}] INTERNAL | w={} | parent={} | children={:?}", 
                        i, weight, parent_str, children);
                }
                FlatNode::Leaf { item, .. } => {
                    println!(" [{}] LEAF     | char='{}' | parent={} | id={:?}", 
                        i, item.content, parent_str, item.id);
                }
            }
        }
        println!("-----------------------------------");
    }
}

#[cfg(test)]
mod debug_test {
    use rand::{Rng, rng};

    use super::*;

    #[test]
    fn trace_manual_insertion() {
        let mut doc = DocumentFlatTree::create_new_doc();
        let id_gen = |c| Id { agent: "debug".into(), counter: c };

        let mut rng = rand::thread_rng();
        for n in 0..10000{
            doc.insert(rng.gen_range(0..=n), 'A', id_gen(n as i32));
        }

        for n in (0..5000).rev(){
            doc.delete(rng.gen_range(0..=n) );
        }
        for n in 0..10000{
            doc.insert(rng.gen_range(0..=n), 'A', id_gen(n as i32));
        }

        for n in 0..10000{
            doc.insert(rng.gen_range(0..=n), 'A', id_gen(n as i32));
            doc.delete(rng.gen_range(0..=n));
        }

        for n in 0..6000{
            doc.insert(0, 'A', id_gen(n as i32));
        }
    }
}

#[cfg(test)]
mod proptests {
    use super::*;
    use proptest::prelude::*;
    use proptest::test_runner::TestCaseError;

    // --- 1. Structure for the fuzzer ---
    #[derive(Debug, Clone)]
    enum Operation {
        Insert { index: usize, content: char, id: Id },
        Delete { index: usize },
    }

    // --- 2. Strategie  ---
    
    fn arb_operations() -> impl Strategy<Value = Vec<Operation>> {
        proptest::collection::vec(
            //choose between insertion and delete
            prop_oneof![
                // Insertion : It can generates any characters, and any id counter
                (any::<usize>(), any::<char>(), any::<i32>()).prop_map(|(idx, content, counter)| {
                    Operation::Insert { 
                        index: idx, 
                        content, 
                        id: Id { agent: "fuzzer".to_string(), counter }
                    }
                }),
                // Delete: It choose any indexes.
                any::<usize>().prop_map(|idx| Operation::Delete { index: idx }),
            ],
            0..100,
        )
    }

    // --- 3. Test functions ---
    fn test_document_invariants<T>(
        initial_content: String,
        operations: Vec<Operation>,
    ) -> Result<(), TestCaseError>
    where 
        T: Document, 
    {
        let mut crdt = T::create_new_doc();
        
        // reference is the string we will compare
        // We use a Vec<char> to avoid issue with UTF-8 characters and len
        let mut reference: Vec<char> = initial_content.chars().collect();
        
        //We insert some string to allow delete from fuzzing, and more complexe insertion
        let mut id_counter = 0;
        for (index, char) in initial_content.chars().enumerate() {
            crdt.insert(index, char, Id { agent: "init".to_string(), counter: id_counter });
            id_counter += 1;
        }

        for op in operations {
            let len = reference.len(); 
            
            match op {
                Operation::Insert { index, content, id } => {
                    //we resize the index to pick in the correct range
                    let valid_index = index % (len + 1); 
                    
                    crdt.insert(valid_index, content, id);
                    reference.insert(valid_index, content);
                }
                Operation::Delete { index } => {
                    //we can't delete with empty string
                    if len > 0 {
                        //we resize the index to pick in the correct range
                        let valid_index = index % len;
                        
                        crdt.delete(valid_index);
                        reference.remove(valid_index);
                    }
                }
            }
        }
        let reference_string: String = reference.into_iter().collect();
        
        prop_assert_eq!(crdt.get_string_content(), reference_string, "Divergence de contenu !");
        
        Ok(())
    }

    proptest! {
        #[test]
        fn consistency_test_document_tree(
            initial_content in ".*", 
            operations in arb_operations() 
        ) {
            test_document_invariants::<DocumentTree>(initial_content, operations)?; 
        }
    }
}