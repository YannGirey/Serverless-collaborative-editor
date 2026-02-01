static INIT: Once = Once::new();

fn setup_test_logger() {
        INIT.call_once(|| {
            // Initialise le logger.
            // is_test(true) permet de capturer la sortie proprement via cargo test
            env_logger::builder().is_test(true).try_init().ok();
        });
}

#[cfg(test)]
mod convergence_tests {
    use super::*;
    use proptest::prelude::*;
    use rand::seq::IndexedRandom;
    use rand::seq::SliceRandom;
    use rand::Rng;
    use rand::thread_rng;
    use std::collections::VecDeque;
    use std::fmt::Debug;

    // --- 1. Defining action and messages ---

    // Instruction from the network
    #[derive(Debug, Clone)]
    enum NetworkOp {
        Insert(Item),
        Delete(Id),
    }

    // Local operations
    #[derive(Debug, Clone)]
    enum LocalAction {
        Insert { index: usize, content: char },
        Delete { index: usize },
    }

    // --- 2. Strategie PropTest ---

    fn arb_scenario(num_agents: usize, max_ops : usize) -> impl Strategy<Value = Vec<Vec<LocalAction>>> {
        // We choose to either insert or delete random values in the string
        let action_strategy = prop_oneof![
            //(any::<usize>(), any::<char>()).prop_map(|(idx, c)| LocalAction::Insert { index: idx, content: c }),
            (any::<usize>(), "[a-zA-Z]") // Génère une String "a"..."Z"
            .prop_map(|(idx, s)| LocalAction::Insert { 
                index: idx, 
                content: s.chars().next().unwrap() 
            }),
            any::<usize>().prop_map(|idx| LocalAction::Delete { index: idx }),
        ];

        //Defining the agents
        proptest::collection::vec(
            proptest::collection::vec(action_strategy, 0..max_ops), // number of operations
            num_agents
        )
    }

    fn run_interleaved_network_test<T: Document + Debug>(scenario: Vec<Vec<LocalAction>>) {
        setup_test_logger();
        let num_agents = scenario.len();
        if num_agents < 2 { return; }

        let mut docs: Vec<T> = (0..num_agents)
        .map(|i| T::create_new_doc(format!("agent_{}", i)))
        .collect();

        // For each agent, we keep track of the local step
        let mut local_cursors = vec![0; num_agents];
        
        // Local counter for each agent (useless here)
        let mut op_counters = vec![0; num_agents];

        // Each agent has a special channel for each other agent
        // When an other agent performs a local action, it is stored as a network operation in the corresponding chanel for the other agent
        // All messages from one channel is ordered (thanks to the counter logic)
        // However, each time an agent try to execute a network operation, it chooses the action from one chanel randomly chosen
        let mut channels: Vec<Vec<VecDeque<NetworkOp>>> = vec![vec![VecDeque::new(); num_agents]; num_agents];

        //use for randomized action taken (either local or network one)
        let mut rng = thread_rng();

        // Use to detect if operations are still running or blocking (which should not happend with random)
        let mut deadlock_watchdog = 0;


        
        loop {
            let agents_with_local_work: Vec<usize> = (0..num_agents)
                .filter(|&i| local_cursors[i] < scenario[i].len())
                .collect();
            
            let mut active_channels: Vec<(usize, usize)> = Vec::new();
            for s in 0..num_agents {
                for r in 0..num_agents {
                    if !channels[s][r].is_empty() {
                        active_channels.push((s, r));
                    }
                }
            }

            if agents_with_local_work.is_empty() && active_channels.is_empty() {
                //there's no operation remaining, and we can check the result
                break;
            }

            deadlock_watchdog += 1;
            if deadlock_watchdog > 10_000 {
                panic!("DEADLOCK: Trop d'itérations sans terminer. Probablement un Delete orphelin.");
            }

            //we decide to do a local operation or a network one
            let do_local = if !agents_with_local_work.is_empty() && !active_channels.is_empty() {
                rng.gen_bool(0.5)
            } else {
                !agents_with_local_work.is_empty()
            };

            if do_local {
                //We decide to do a local action from one random agent
                let agent_idx = *agents_with_local_work.choose(&mut rng).unwrap();
                let action = &scenario[agent_idx][local_cursors[agent_idx]];
                
                let doc = &mut docs[agent_idx];
                let agent_name = format!("agent_{}", agent_idx);
                let current_len = doc.get_len();

                // Each local operation produce a network operation for other agents if it worked
                let network_op_produced = match action {
                    LocalAction::Insert { index, content } => {
                        let valid_index = index % (current_len + 1);
                        let id = Id::Common { agent: agent_name, counter: op_counters[agent_idx] };
                        op_counters[agent_idx] += 1;

                        let item = doc.insert(valid_index, *content, id);
                        Some(NetworkOp::Insert(item))
                    }
                    LocalAction::Delete { index } => {
                        if current_len > 0 {
                            let valid_index = index % current_len;
                            doc.delete(valid_index).map(NetworkOp::Delete)
                        } else {
                            None
                        }
                    }
                };

                if let Some(op) = network_op_produced {
                    for receiver_idx in 0..num_agents {
                        if agent_idx != receiver_idx {
                            channels[agent_idx][receiver_idx].push_back(op.clone());
                        }
                    }
                }

                local_cursors[agent_idx] += 1;
                deadlock_watchdog = 0; //We progressed, so no deadlock for the moment

            } else {
                //We choose a sender and a receiver from the network, and do its action
                let (sender, receiver) = *active_channels.choose(&mut rng).unwrap();
                let op = channels[sender][receiver].front().unwrap().clone();
                let doc = &mut docs[receiver];

                //Success define if, to do the operation, we need to wait for other operations before or not.
                let success = match op {
                    NetworkOp::Insert(item) => {
                        match doc.insert_instruction(item){
                            InsertInstructionResult::InsertAt(_) => true,
                            _ => false,
                        }
                    }
                    NetworkOp::Delete(id) => {
                        match doc.delete_instruction(id){
                            DeleteInstructionResult::NotFound => false,
                            _ => true,
                        }
                    }
                };
                
                if success {
                    // if we succede, we can remove the operation from the network, and we made progress
                    // else, we let the operation in the network, and thanks to the random, we hope
                    // the corresponding insert operation will be done before we considere it is a deadlock
                    channels[sender][receiver].pop_front();
                    deadlock_watchdog = 0; 
                }
            }
        }

        // finally, we verify that the content is the same for all agents
        let ref_content = docs[0].get_string_content();
        for i in 1..num_agents {
            let other_content = docs[i].get_string_content();

            let tree0 = &docs[0];
            let treei = &docs[i];

            assert_eq!(ref_content,other_content," 
            Test failed: Divergence de contenu entre les agents: agent 0 : [{ref_content}] , agent 1 : [{other_content}]\r\n\n
            Tree 0 : {tree0:#?} \nTree 1 : {treei:#?}");
            //panic!("Test failed: Divergence de contenu entre les agents: {ref_content} , {other_content}");
        }
    }

    // --- 4. L'Exécution PropTest ---

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1))] // 10000 tests aléatoires

        #[test]
        fn test_convergence_document_tree(scenario in arb_scenario(5,2)) { //number of agents, up to number of operations
            // On instancie le test générique avec notre implémentation concrète
            run_interleaved_network_test::<DocumentTree>(scenario);
        }
    }
}