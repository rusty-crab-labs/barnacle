attempts = {"count": 0}


def test_passes():
    assert 1 == 1


def test_fails_once_then_passes():
    attempts["count"] += 1
    assert attempts["count"] == 2


def test_always_fails():
    assert 1 == 2
