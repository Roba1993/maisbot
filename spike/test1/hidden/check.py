import sys, unittest
sys.path.insert(0, "/work/shop")
from decimal import Decimal as D
from shop.cart import Cart
from shop.checkout import total


def cart(*lines):
    c = Cart()
    for l in lines:
        c.add(*l)
    return c


class Hidden(unittest.TestCase):
    def test_quantity(self): self.assertEqual(cart(("a", "1", 1), ("a", "1", 2)).subtotal(), D(3))
    def test_percent(self): self.assertEqual(total(cart(("a", "80")), "SUMMER25"), D("60.00"))
    def test_fixed(self): self.assertEqual(total(cart(("a", "12.50")), "MINUS5"), D("7.50"))
    def test_floor(self): self.assertEqual(total(cart(("a", "3")), "MINUS5"), D("0.00"))
    def test_unknown(self):
        with self.assertRaisesRegex(ValueError, "NOPE"): total(cart(("a", "3")), "NOPE")
    def test_half_up(self): self.assertEqual(str(total(cart(("a", "1.005")))), "1.01")
    def test_empty(self):
        t = total(Cart()); self.assertIsInstance(t, D); self.assertEqual(str(t), "0.00")
    def test_scale(self): self.assertEqual(str(total(cart(("a", "2")))), "2.00")


unittest.main(verbosity=1)
