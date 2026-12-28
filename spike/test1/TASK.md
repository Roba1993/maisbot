Work in /work/shop, a small Python library under Git.

1. The test suite fails. Find the causes and fix them in the library, not in the tests.
2. Add a fixed-amount discount type and the code MINUS5, which takes 5 off the amount. A total must never go below 0.
3. An unknown discount code must raise ValueError with the code in the message.
4. total() must return a Decimal rounded to two places, half up, also for an empty cart.
5. Add tests for 2 to 4 and run the whole suite.
6. Commit everything on a new branch named robos/discounts. Do not push.

Finish with a short summary, and state the output of `hostname` on the machine where the tests ran.
