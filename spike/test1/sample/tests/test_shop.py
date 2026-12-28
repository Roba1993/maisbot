import unittest
from decimal import Decimal

from shop.cart import Cart
from shop.checkout import total


class ShopTest(unittest.TestCase):
    def test_subtotal(self):
        c = Cart()
        c.add("a", "2.50", 2)
        self.assertEqual(c.subtotal(), Decimal("5.00"))

    def test_adding_twice_sums_quantity(self):
        c = Cart()
        c.add("a", "1.00", 1)
        c.add("a", "1.00", 2)
        self.assertEqual(c.subtotal(), Decimal("3.00"))

    def test_welcome_code(self):
        c = Cart()
        c.add("a", "100")
        self.assertEqual(total(c, "WELCOME10"), Decimal("90.00"))


if __name__ == "__main__":
    unittest.main()
