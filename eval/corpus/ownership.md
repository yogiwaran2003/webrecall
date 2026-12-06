# Ownership

Every value has exactly one owner. When the owner goes out of scope, Rust calls `drop`
and the value is freed. References borrow a value without taking ownership; the borrow
checker ensures no reference outlives the data it points to.
